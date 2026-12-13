//! Announce-line parsing and release-name metadata.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;

use super::models::{IndexerDef, Release};

/// Longest announce line we try to match; IRC caps lines at 512 bytes, but a
/// server may send longer ones with IRCv3 tags.
const MAX_LINE_BYTES: usize = 4096;
const MAX_PATTERN_BYTES: usize = 4096;

/// Remove mIRC formatting codes (bold, colour, italic, underline, reverse,
/// reset, monospace, strikethrough).
pub fn strip_formatting(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x02' | '\x0f' | '\x16' | '\x1d' | '\x1e' | '\x1f' | '\x11' => {}
            '\x03' => {
                // \x03[fg[,bg]] with fg/bg one or two digits.
                for _ in 0..2 {
                    if chars.peek().is_some_and(|c| c.is_ascii_digit()) {
                        chars.next();
                    }
                }
                let mut look = chars.clone();
                if look.next() == Some(',') && look.peek().is_some_and(|c| c.is_ascii_digit()) {
                    chars.next();
                    for _ in 0..2 {
                        if chars.peek().is_some_and(|c| c.is_ascii_digit()) {
                            chars.next();
                        }
                    }
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// Parse a human size: `"1.5 GB"`, `"700MiB"`, `"1024"` (bytes). Decimal and
/// binary units are both read as binary, as trackers mix them freely.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is checked finite and non-negative; sizes fit in u64"
)]
pub fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim().replace(',', "");
    let split = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let num: f64 = num.parse().ok()?;
    let unit = unit.trim().to_ascii_lowercase();
    let mult: f64 = match unit.trim_end_matches('b').trim_end_matches('i') {
        "" => 1.0,
        "k" => 1024.0,
        "m" => 1024.0 * 1024.0,
        "g" => 1024.0 * 1024.0 * 1024.0,
        "t" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    if !num.is_finite() || num < 0.0 {
        return None;
    }
    Some((num * mult) as u64)
}

/// Format a byte count the way the filter reasons print it.
#[allow(clippy::cast_precision_loss, reason = "display only")]
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.2} {}", UNITS[i])
    }
}

/// Lower-case, separators collapsed to single spaces. Two announces of the
/// same release on different trackers normalise to the same key.
pub fn normalize_name(name: &str) -> String {
    name.split(|c: char| !c.is_alphanumeric())
        .filter(|p| !p.is_empty())
        .map(|p| p.to_lowercase())
        .collect::<Vec<_>>()
        .join(" ")
}

/// An indexer definition with its patterns compiled.
pub struct CompiledIndexer {
    pub def: IndexerDef,
    patterns: Vec<Regex>,
}

impl CompiledIndexer {
    pub fn new(def: IndexerDef) -> anyhow::Result<Self> {
        if def.patterns.is_empty() {
            anyhow::bail!("indexer {} has no announce patterns", def.id);
        }
        let mut patterns = Vec::with_capacity(def.patterns.len());
        for p in &def.patterns {
            if p.len() > MAX_PATTERN_BYTES {
                anyhow::bail!("announce pattern longer than {MAX_PATTERN_BYTES} bytes");
            }
            let re = Regex::new(p).map_err(|e| anyhow::anyhow!("invalid announce pattern: {e}"))?;
            if !re.capture_names().flatten().any(|n| n == "torrentName") {
                anyhow::bail!("announce pattern {p:?} has no (?P<torrentName>...) group");
            }
            patterns.push(re);
        }
        Ok(Self { def, patterns })
    }

    /// Whether a message from `nick` in `channel` is one this indexer reads.
    pub fn accepts(&self, network_id: &str, channel: &str, nick: &str) -> bool {
        self.def.enabled
            && self.def.network_id == network_id
            && (self.def.channels.is_empty()
                || self
                    .def
                    .channels
                    .iter()
                    .any(|c| c.eq_ignore_ascii_case(channel)))
            && (self.def.announcers.is_empty()
                || self
                    .def
                    .announcers
                    .iter()
                    .any(|a| a.eq_ignore_ascii_case(nick)))
    }

    /// Parse one announce line. `None` when no pattern matches.
    pub fn parse(&self, channel: &str, announcer: &str, line: &str) -> Option<Release> {
        let clean = strip_formatting(line);
        let mut text = clean.trim();
        if text.len() > MAX_LINE_BYTES {
            let mut end = MAX_LINE_BYTES;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text = &text[..end];
        }
        let caps = self.patterns.iter().find_map(|re| re.captures(text))?;
        let mut vars: BTreeMap<String, String> = BTreeMap::new();
        for re in &self.patterns {
            for name in re.capture_names().flatten() {
                if let Some(m) = caps.name(name) {
                    vars.insert(name.to_string(), m.as_str().trim().to_string());
                }
            }
        }
        let name = vars.get("torrentName")?.clone();
        if name.is_empty() {
            return None;
        }
        let get = |k: &str| vars.get(k).filter(|v| !v.is_empty()).cloned();

        let meta = ReleaseMeta::from_name(&name);
        let tags: Vec<String> = get("tags")
            .map(|t| {
                t.split([',', '|', '/'])
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let freeleech = get("freeleech").is_some_and(|f| {
            let f = f.to_ascii_lowercase();
            !matches!(f.as_str(), "" | "no" | "false" | "0")
        }) || tags
            .iter()
            .any(|t| t.eq_ignore_ascii_case("freeleech") || t.eq_ignore_ascii_case("fl"));

        let mut release = Release {
            indexer_id: self.def.id.clone(),
            indexer_name: self.def.name.clone(),
            network_id: self.def.network_id.clone(),
            channel: channel.to_string(),
            announcer: announcer.to_string(),
            raw: text.to_string(),
            normalized: normalize_name(&name),
            torrent_id: get("torrentId"),
            category: get("category"),
            size: get("size").and_then(|s| parse_size(&s)),
            uploader: get("uploader"),
            tags,
            freeleech,
            resolution: get("resolution").or(meta.resolution),
            source: get("source").or(meta.source),
            codec: get("codec").or(meta.codec),
            hdr: meta.hdr,
            group: get("group").or(meta.group),
            year: get("year").and_then(|y| y.parse().ok()).or(meta.year),
            name,
            download_url: None,
        };
        release.download_url = self.download_url(&vars);
        Some(release)
    }

    /// Render the download URL from captured variables and settings.
    fn download_url(&self, vars: &BTreeMap<String, String>) -> Option<String> {
        if self.def.download_url_template.trim().is_empty() {
            return vars.get("url").cloned();
        }
        render_template(
            &self.def.download_url_template,
            vars,
            &self.def.settings,
            true,
        )
    }

    /// Headers for the torrent fetch: the templated `headers` plus `Cookie`
    /// from a `cookie` setting.
    pub fn fetch_headers(&self, release: &Release) -> Vec<(String, String)> {
        let mut vars = BTreeMap::new();
        if let Some(id) = &release.torrent_id {
            vars.insert("torrentId".to_string(), id.clone());
        }
        vars.insert("torrentName".to_string(), release.name.clone());
        let mut out: Vec<(String, String)> = self
            .def
            .headers
            .iter()
            .filter_map(|(k, v)| {
                render_template(v, &vars, &self.def.settings, false).map(|v| (k.clone(), v))
            })
            .collect();
        if let Some(cookie) = self.def.settings.get("cookie")
            && !out.iter().any(|(k, _)| k.eq_ignore_ascii_case("cookie"))
        {
            out.push(("Cookie".to_string(), cookie.clone()));
        }
        out
    }
}

/// Replace `{key}` with a captured variable or a setting. Returns `None` when
/// a key is unknown, so a half-rendered URL is never fetched.
pub fn render_template(
    template: &str,
    vars: &BTreeMap<String, String>,
    settings: &BTreeMap<String, String>,
    url_encode: bool,
) -> Option<String> {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let end = after.find('}')?;
        let key = after[..end].trim();
        let value = vars.get(key).or_else(|| settings.get(key))?;
        if url_encode {
            out.push_str(&urlencoding::encode(value));
        } else {
            out.push_str(value);
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Some(out)
}

/// Metadata read from a scene-style release name.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ReleaseMeta {
    pub resolution: Option<String>,
    pub source: Option<String>,
    pub codec: Option<String>,
    pub hdr: Vec<String>,
    pub group: Option<String>,
    pub year: Option<u16>,
}

static RE_RESOLUTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(2160p|1080p|1080i|720p|576p|480p|4k|uhd)\b").unwrap());
static RE_SOURCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(remux|web[ .-]?dl|webrip|web|blu[ .-]?ray|bdrip|brrip|hdtv|dvdrip|dvd|hdrip|uhd[ .-]?bluray)\b",
    )
    .unwrap()
});
static RE_CODEC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(x264|x265|h[ .]?264|h[ .]?265|hevc|avc|av1|xvid|vc-?1|mpeg-?2)\b").unwrap()
});
static RE_HDR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(hdr10\+|hdr10plus|hdr10|hdr|dv|dovi|dolby[ .]?vision|hlg)(?:\b|$)").unwrap()
});
static RE_YEAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(19[0-9]{2}|20[0-9]{2})\b").unwrap());
static RE_GROUP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"-([A-Za-z0-9_]+)(?:\.[a-z0-9]{2,4})?$").unwrap());

fn canonical_source(s: &str) -> String {
    let l = s.to_ascii_lowercase().replace([' ', '.', '-'], "");
    match l.as_str() {
        "webdl" => "WEB-DL".into(),
        "webrip" => "WEBRip".into(),
        "web" => "WEB".into(),
        "bluray" | "uhdbluray" => "BluRay".into(),
        "remux" => "Remux".into(),
        "hdtv" => "HDTV".into(),
        "bdrip" => "BDRip".into(),
        "brrip" => "BRRip".into(),
        "dvdrip" => "DVDRip".into(),
        "dvd" => "DVD".into(),
        "hdrip" => "HDRip".into(),
        _ => s.to_string(),
    }
}

fn canonical_codec(s: &str) -> String {
    let l = s.to_ascii_lowercase().replace([' ', '.', '-'], "");
    match l.as_str() {
        "h264" | "avc" => "H.264".into(),
        "h265" | "hevc" => "H.265".into(),
        "x264" => "x264".into(),
        "x265" => "x265".into(),
        "av1" => "AV1".into(),
        "xvid" => "XviD".into(),
        "vc1" => "VC-1".into(),
        "mpeg2" => "MPEG-2".into(),
        _ => s.to_string(),
    }
}

fn canonical_hdr(s: &str) -> String {
    let l = s.to_ascii_lowercase().replace([' ', '.'], "");
    match l.as_str() {
        "hdr10+" | "hdr10plus" => "HDR10+".into(),
        "hdr10" => "HDR10".into(),
        "hdr" => "HDR".into(),
        "dv" | "dovi" | "dolbyvision" => "DV".into(),
        "hlg" => "HLG".into(),
        _ => s.to_string(),
    }
}

impl ReleaseMeta {
    pub fn from_name(name: &str) -> Self {
        let resolution = RE_RESOLUTION.find(name).map(|m| {
            let l = m.as_str().to_ascii_lowercase();
            match l.as_str() {
                "4k" | "uhd" => "2160p".to_string(),
                _ => l,
            }
        });
        let mut source = RE_SOURCE.find(name).map(|m| canonical_source(m.as_str()));
        if RE_SOURCE
            .find_iter(name)
            .any(|m| m.as_str().eq_ignore_ascii_case("remux"))
        {
            source = Some("Remux".into());
        }
        let codec = RE_CODEC.find(name).map(|m| canonical_codec(m.as_str()));
        let mut hdr: Vec<String> = Vec::new();
        for m in RE_HDR.find_iter(name) {
            let h = canonical_hdr(m.as_str());
            if !hdr.contains(&h) {
                hdr.push(h);
            }
        }
        // The year closest to the end that is not part of the resolution.
        let year = RE_YEAR
            .find_iter(name)
            .filter_map(|m| m.as_str().parse::<u16>().ok())
            .filter(|y| *y != 2160 && *y != 1080)
            .last();
        let group = RE_GROUP
            .captures(name.trim())
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().to_string());
        Self {
            resolution,
            source,
            codec,
            hdr,
            group,
            year,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn indexer(patterns: &[&str], template: &str) -> CompiledIndexer {
        let mut settings = BTreeMap::new();
        settings.insert("passkey".to_string(), "pk/1".to_string());
        settings.insert("cookie".to_string(), "uid=1; pass=x".to_string());
        CompiledIndexer::new(IndexerDef {
            id: "t1".into(),
            name: "Tracker One".into(),
            enabled: true,
            network_id: "net".into(),
            channels: vec!["#announce".into()],
            announcers: vec!["Bot".into()],
            patterns: patterns.iter().map(|s| s.to_string()).collect(),
            download_url_template: template.into(),
            settings,
            headers: BTreeMap::new(),
        })
        .unwrap()
    }

    const PATTERN: &str = r"^New Torrent: (?P<torrentName>.+?) \[(?P<category>[^\]]+)\] Size: (?P<size>[\d.]+ ?[KMGT]i?B) Uploader: (?P<uploader>\S+)(?: Tags: (?P<tags>[^|]+?))?(?: (?P<freeleech>FREELEECH))? - https?://\S+/torrents/(?P<torrentId>\d+)$";

    #[test]
    fn strips_irc_formatting() {
        assert_eq!(
            strip_formatting("\x02bold\x02 \x0304,12red\x03 x"),
            "bold red x"
        );
        assert_eq!(strip_formatting("\x0312blue\x0f"), "blue");
        assert_eq!(strip_formatting("\x03,x"), ",x");
    }

    #[test]
    fn parses_sizes() {
        assert_eq!(parse_size("1024"), Some(1024));
        assert_eq!(parse_size("1.5 GB"), Some(1_610_612_736));
        assert_eq!(parse_size("700MiB"), Some(734_003_200));
        assert_eq!(parse_size("2 TB"), Some(2 * 1024u64.pow(4)));
        assert_eq!(parse_size("1,024 KB"), Some(1024 * 1024));
        assert_eq!(parse_size("lots"), None);
        assert_eq!(parse_size("5 PB"), None);
    }

    #[test]
    fn parses_an_announce() {
        let idx = indexer(&[PATTERN], "https://t.example/dl/{torrentId}/{passkey}");
        let line = "\x02New Torrent:\x02 Some.Movie.2024.2160p.UHD.BluRay.REMUX.HDR10.DV.HEVC-GRP [Movies/UHD] Size: 58.3 GiB Uploader: anon Tags: 4k, hdr FREELEECH - https://t.example/torrents/12345";
        let r = idx.parse("#announce", "Bot", line).expect("matches");
        assert_eq!(
            r.name,
            "Some.Movie.2024.2160p.UHD.BluRay.REMUX.HDR10.DV.HEVC-GRP"
        );
        assert_eq!(r.category.as_deref(), Some("Movies/UHD"));
        assert_eq!(r.size, parse_size("58.3 GiB"));
        assert_eq!(r.uploader.as_deref(), Some("anon"));
        assert_eq!(r.tags, vec!["4k", "hdr"]);
        assert!(r.freeleech);
        assert_eq!(r.torrent_id.as_deref(), Some("12345"));
        assert_eq!(
            r.download_url.as_deref(),
            Some("https://t.example/dl/12345/pk%2F1")
        );
        assert_eq!(r.resolution.as_deref(), Some("2160p"));
        assert_eq!(r.source.as_deref(), Some("Remux"));
        assert_eq!(r.codec.as_deref(), Some("H.265"));
        assert_eq!(r.hdr, vec!["HDR10", "DV"]);
        assert_eq!(r.group.as_deref(), Some("GRP"));
        assert_eq!(r.year, Some(2024));
        assert_eq!(
            r.normalized,
            "some movie 2024 2160p uhd bluray remux hdr10 dv hevc grp"
        );
    }

    #[test]
    fn unmatched_line_is_none() {
        let idx = indexer(&[PATTERN], "");
        assert!(idx.parse("#announce", "Bot", "hello there").is_none());
    }

    #[test]
    fn second_pattern_is_tried() {
        let idx = indexer(
            &[
                PATTERN,
                r"^\[(?P<category>\w+)\] (?P<torrentName>\S+) (?P<url>https://\S+)$",
            ],
            "",
        );
        let r = idx
            .parse(
                "#announce",
                "Bot",
                "[TV] Show.S01E02.1080p.WEB.h264-X https://t/1.torrent",
            )
            .unwrap();
        assert_eq!(r.download_url.as_deref(), Some("https://t/1.torrent"));
        assert_eq!(r.codec.as_deref(), Some("H.264"));
        assert_eq!(r.source.as_deref(), Some("WEB"));
    }

    #[test]
    fn template_with_unknown_key_is_refused() {
        let idx = indexer(&[PATTERN], "https://t/{torrentId}/{nope}");
        let line = "New Torrent: A.B [X] Size: 1 GB Uploader: u - https://t/torrents/1";
        let r = idx.parse("#announce", "Bot", line).unwrap();
        assert_eq!(r.download_url, None);
    }

    #[test]
    fn accepts_checks_channel_and_announcer() {
        let idx = indexer(&[PATTERN], "");
        assert!(idx.accepts("net", "#ANNOUNCE", "bot"));
        assert!(!idx.accepts("net", "#chat", "bot"));
        assert!(!idx.accepts("net", "#announce", "someone"));
        assert!(!idx.accepts("other", "#announce", "bot"));
    }

    #[test]
    fn pattern_without_name_group_is_refused() {
        let def = IndexerDef {
            id: "x".into(),
            name: "x".into(),
            enabled: true,
            network_id: "n".into(),
            channels: vec![],
            announcers: vec![],
            patterns: vec![r"(?P<torrentId>\d+)".into()],
            download_url_template: String::new(),
            settings: BTreeMap::new(),
            headers: BTreeMap::new(),
        };
        assert!(CompiledIndexer::new(def).is_err());
    }

    #[test]
    fn cookie_setting_becomes_a_header() {
        let idx = indexer(&[PATTERN], "");
        let headers = idx.fetch_headers(&Release::default());
        assert_eq!(
            headers,
            vec![("Cookie".to_string(), "uid=1; pass=x".to_string())]
        );
    }

    #[test]
    fn release_meta_from_name() {
        let m = ReleaseMeta::from_name("Show.Name.S02E03.720p.HDTV.x264-LOL");
        assert_eq!(m.resolution.as_deref(), Some("720p"));
        assert_eq!(m.source.as_deref(), Some("HDTV"));
        assert_eq!(m.codec.as_deref(), Some("x264"));
        assert_eq!(m.group.as_deref(), Some("LOL"));
        assert_eq!(m.year, None);
        let m = ReleaseMeta::from_name("Film 1999 1080p WEB-DL DDP5.1 H.264-NTb.mkv");
        assert_eq!(m.source.as_deref(), Some("WEB-DL"));
        assert_eq!(m.year, Some(1999));
        assert_eq!(m.group.as_deref(), Some("NTb"));
    }
}
