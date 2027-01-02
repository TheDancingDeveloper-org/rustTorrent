//! Redact secrets, tokens, passkeys, auth headers, and home-directory
//! usernames from log text before it is copied to the clipboard or exported
//! for bug reports.

use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::LazyLock,
};

use regex::Regex;

/// Placeholder replacing redacted values.
pub const REDACTED: &str = "<redacted>";

/// Maximum bytes read from the tail of a log file so clipboard copies and
/// HTTP responses stay bounded even for very large logs.
pub const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

// Compiled once and reused across every scrub call.
static URL_USERINFO_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"([a-zA-Z][a-zA-Z0-9+.\-]*://)([^/\s:@?#]+):([^/\s@?#]+)@")
        .expect("valid url userinfo regex")
});

static AUTH_SCHEME_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(Bearer|Basic)\s+([A-Za-z0-9._~+/=\-]{4,})")
        .expect("valid auth scheme regex")
});

static QUERY_SECRET_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)([?&](?:passkey|torrent_pass|rsskey|rss_key|apikey|api_key|apiKey|token|access_token|refresh_token|auth|auth_token|secret|password|passwd|pwd|key|signature|sig)=)([^&\s\x22'\x29\x3e]+)",
    )
    .expect("valid query secret regex")
});

static JSON_SECRET_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)("(?P<key>password|passwd|pwd|secret|token|access_token|refresh_token|api_key|apikey|x-api-key|auth_token|session_token|client_secret|cookie|set-cookie|authorization|private_key|passkey|rss_key|rsskey|webhook_secret|pushover_token|pushover_user|pushbullet_token|nickserv_password|sasl_password|proxy_password|jwt)"\s*:\s*")([^"]*)(")"#,
    )
    .expect("valid json secret regex")
});

static KV_SECRET_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\b(password|passwd|pwd|secret|token|access_token|refresh_token|api_key|apikey|x-api-key|auth_token|session_token|client_secret|cookie|set-cookie|private_key|passkey|rss_key|rsskey|webhook_secret|pushover_token|pushover_user|pushbullet_token|nickserv_password|sasl_password|proxy_password|jwt)\s*([=:])\s*(?:"([^"]*)"|'([^']*)'|([^\s,;}\]]+))"#,
    )
    .expect("valid kv secret regex")
});

static IRC_PASS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?im)(\bPASS\s+)([^\s\r\n]+)").expect("valid irc pass regex")
});

static IRC_NICKSERV_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?im)(\bPRIVMSG\s+NickServ\s*:\s*)([^\r\n]+)")
        .expect("valid irc nickserv regex")
});

static UNIX_HOME_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(/(?:home|Users)/)([^/\s:'\x22,;)\]]+)")
        .expect("valid unix home regex")
});

static WIN_HOME_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)([A-Za-z]:\\Users\\)([^\\\s:'\x22,;)\]]+)")
        .expect("valid windows home regex")
});

/// Scrub sensitive values from log text (passwords, tokens, API keys, tracker
/// passkeys, cookies, URL credentials, IRC auth lines, and home usernames).
pub fn scrub_log_text(input: &str) -> String {
    let out = URL_USERINFO_RE.replace_all(input, "${1}${2}:<redacted>@");
    let out = AUTH_SCHEME_RE.replace_all(&out, "${1} <redacted>");
    let out = QUERY_SECRET_RE.replace_all(&out, "${1}<redacted>");
    let out = JSON_SECRET_RE.replace_all(&out, |caps: &regex::Captures<'_>| {
        let prefix = &caps[1];
        let val = &caps[3];
        let suffix = &caps[4];
        if val.is_empty() || val == REDACTED {
            caps[0].to_owned()
        } else {
            format!("{prefix}{REDACTED}{suffix}")
        }
    });
    let out = KV_SECRET_RE.replace_all(&out, |caps: &regex::Captures<'_>| {
        let key = &caps[1];
        let sep = &caps[2];
        if let Some(m) = caps.get(3) {
            let val = m.as_str();
            if val.is_empty() || val == REDACTED {
                return caps[0].to_owned();
            }
            format!("{key}{sep}\"{REDACTED}\"")
        } else if let Some(m) = caps.get(4) {
            let val = m.as_str();
            if val.is_empty() || val == REDACTED {
                return caps[0].to_owned();
            }
            format!("{key}{sep}'{REDACTED}'")
        } else {
            let val = caps.get(5).map(|m| m.as_str()).unwrap_or("");
            if val.is_empty() || val == REDACTED {
                return caps[0].to_owned();
            }
            format!("{key}{sep}{REDACTED}")
        }
    });
    let out = IRC_PASS_RE.replace_all(&out, "${1}<redacted>");
    let out = IRC_NICKSERV_RE.replace_all(&out, "${1}<redacted>");
    let out = UNIX_HOME_RE.replace_all(&out, "${1}<redacted>");
    let out = WIN_HOME_RE.replace_all(&out, "${1}<redacted>");
    out.into_owned()
}

/// Resolve the active log file path, falling back to the most recently
/// modified rotated file (`<file_name>.*`) in the same directory.
pub fn resolve_log_file(configured: &Path) -> Option<PathBuf> {
    if configured.is_file() {
        return Some(configured.to_path_buf());
    }
    let dir = configured.parent().filter(|p| !p.as_os_str().is_empty())?;
    let base = configured.file_name()?.to_str()?;
    let prefix = format!("{base}.");
    let entries = std::fs::read_dir(dir).ok()?;
    entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let path = entry.path();
            if !path.is_file() {
                return None;
            }
            let name = path.file_name()?.to_str()?;
            if !name.starts_with(&prefix) {
                return None;
            }
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some((modified, path))
        })
        .max_by_key(|(modified, _)| *modified)
        .map(|(_, path)| path)
}

/// Read up to the last `max_bytes` of `path` as UTF-8 (lossy if truncated on
/// a multi-byte boundary) and scrub it.
pub fn read_and_scrub_log_file(path: &Path, max_bytes: u64) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let truncated = len > max_bytes;
    if truncated {
        file.seek(SeekFrom::End(-(max_bytes as i64)))?;
    }
    let mut buf = Vec::with_capacity(len.min(max_bytes) as usize);
    file.read_to_end(&mut buf)?;
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if truncated {
        if let Some(idx) = text.find('\n') {
            text = text[idx + 1..].to_owned();
        }
        text.insert_str(0, "[... older log lines omitted ...]\n");
    }
    Ok(scrub_log_text(&text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrubs_url_credentials_and_query_passkeys() {
        let raw = "connecting to http://alice:supersecret@proxy.example:8080\n\
                   announce https://tracker.example/announce?passkey=deadbeef1234&uploaded=0\n";
        let scrubbed = scrub_log_text(raw);
        assert!(scrubbed.contains("http://alice:<redacted>@proxy.example:8080"));
        assert!(!scrubbed.contains("supersecret"));
        assert!(scrubbed.contains("passkey=<redacted>&uploaded=0"));
        assert!(!scrubbed.contains("deadbeef1234"));
    }

    #[test]
    fn scrubs_auth_headers_json_and_kv_secrets() {
        let raw = "Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.abc.def\n\
                   {\"api_key\":\"rtb_secretkey123\",\"level\":\"INFO\"}\n\
                   password=hunter2 token=\"abc def\" empty=\"\"\n";
        let scrubbed = scrub_log_text(raw);
        assert!(scrubbed.contains("Bearer <redacted>"));
        assert!(!scrubbed.contains("eyJhbGciOiJIUzI1NiJ9"));
        assert!(scrubbed.contains(r#""api_key":"<redacted>""#));
        assert!(scrubbed.contains(r#""level":"INFO""#));
        assert!(!scrubbed.contains("rtb_secretkey123"));
        assert!(scrubbed.contains("password=<redacted>"));
        assert!(scrubbed.contains("token=\"<redacted>\""));
        assert!(scrubbed.contains("empty=\"\""));
        assert!(!scrubbed.contains("hunter2"));
    }

    #[test]
    fn scrubs_irc_and_home_paths() {
        let raw = "IRC > PASS myircpass\n\
                   IRC > PRIVMSG NickServ :IDENTIFY mypass\n\
                   saved to /home/alice/Downloads/file.iso and C:\\Users\\bob\\Downloads\n";
        let scrubbed = scrub_log_text(raw);
        assert!(scrubbed.contains("PASS <redacted>"));
        assert!(scrubbed.contains("PRIVMSG NickServ :<redacted>"));
        assert!(scrubbed.contains("/home/<redacted>/Downloads/file.iso"));
        assert!(scrubbed.contains("C:\\Users\\<redacted>\\Downloads"));
        assert!(!scrubbed.contains("myircpass"));
        assert!(!scrubbed.contains("mypass"));
        assert!(!scrubbed.contains("alice"));
        assert!(!scrubbed.contains("bob"));
    }

    #[test]
    fn resolve_log_file_finds_rotated_file() {
        let dir = tempfile::tempdir().unwrap();
        let bare = dir.path().join("rtbit.log");
        let rolled = dir.path().join("rtbit.log.2026-10-17");
        std::fs::write(&rolled, "password=secret\n").unwrap();
        let resolved = resolve_log_file(&bare).unwrap();
        assert_eq!(resolved, rolled);
        let scrubbed = read_and_scrub_log_file(&resolved, MAX_LOG_BYTES).unwrap();
        assert_eq!(scrubbed, "password=<redacted>\n");
    }

    #[test]
    fn read_and_scrub_truncates_large_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rtbit.log");
        std::fs::write(&path, "first line\nsecond line token=abc\nthird line\n").unwrap();
        let scrubbed = read_and_scrub_log_file(&path, 30).unwrap();
        assert!(scrubbed.starts_with("[... older log lines omitted ...]\n"));
        assert!(scrubbed.contains("third line"));
        assert!(!scrubbed.contains("abc"));
    }
}
