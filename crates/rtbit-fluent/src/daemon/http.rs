//! The plain-HTTP calls the supervisor makes to its loopback daemon: `GET /healthz` (with the
//! instance id), sign-in, and the graceful `POST /api/v2/app/shutdown`. Blocking and dependency-free; the supervisor runs on its
//! own thread.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use super::credentials::AdminPassword;

const TIMEOUT: Duration = Duration::from_secs(3);

struct Response {
    status: u16,
    headers: Vec<(String, String)>,
}

fn request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) -> std::io::Result<Response> {
    let mut stream = TcpStream::connect_timeout(&addr, TIMEOUT)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (name, value) in extra_headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    // A reply that stops before a complete HTTP head (nothing at all, as when the server
    // closes while shutting down, or a head cut short) is a failed request, not a wrong
    // answer: `UnexpectedEof`. Only bytes that cannot be HTTP are `InvalidData`.
    if raw.windows(4).all(|w| w != b"\r\n\r\n") && http_prefix(&raw) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "HTTP response ended before its head",
        ));
    }
    parse_response(&raw).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidData, "malformed HTTP response")
    })
}

/// Whether `raw` could be the start of an HTTP response (empty, a prefix of `HTTP/`, or
/// beginning with it).
fn http_prefix(raw: &[u8]) -> bool {
    let n = raw.len().min(5);
    raw[..n] == b"HTTP/"[..n]
}

fn parse_response(raw: &[u8]) -> Option<Response> {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&raw[..end]).ok()?;
    let mut lines = head.split("\r\n");
    let status = lines.next()?.split(' ').nth(1)?.parse().ok()?;
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    Some(Response { status, headers })
}

/// The header rtbit's `/healthz` carries its instance id in (librtbit `INSTANCE_ID_HEADER`).
const INSTANCE_ID_HEADER: &str = "x-rtbit-instance";

/// `GET /healthz`: the instance id it returned, when it answered 200 with one. Anything else
/// that answers on the address (no header, another id, another status) gives `None`.
pub fn healthz_instance(addr: SocketAddr) -> Option<String> {
    healthz_probe(addr).ok().flatten()
}

/// Like [`healthz_instance`], but tells "could not ask" (`Err`: refused, timed out, reset)
/// apart from "something answered without our id" (`Ok(None)`). A reply that is not HTTP is
/// something else answering on the address, so it is `Ok(None)` too; a reply that ends
/// before a complete HTTP head (an empty close included) is `Err`.
pub fn healthz_probe(addr: SocketAddr) -> std::io::Result<Option<String>> {
    let reply = match request(addr, "GET", "/healthz", &[], b"") {
        Ok(reply) => reply,
        Err(err) if err.kind() == std::io::ErrorKind::InvalidData => return Ok(None),
        Err(err) => return Err(err),
    };
    if reply.status != 200 {
        return Ok(None);
    }
    Ok(reply
        .headers
        .into_iter()
        .find(|(name, _)| name == INSTANCE_ID_HEADER)
        .map(|(_, value)| value)
        .filter(|value| !value.is_empty()))
}

/// The result of a sign-in attempt.
#[derive(Debug, PartialEq, Eq)]
pub enum Login {
    /// Signed in; the session id.
    Accepted(String),
    /// The daemon answered and refused the credentials (HTTP status).
    Refused(u16),
}

/// Sign in to the WebUI API v2 compat layer. `Err` means the daemon could not be asked (or
/// answered without a session); errors never contain the password.
pub fn login(addr: SocketAddr, username: &str, password: &AdminPassword) -> Result<Login, String> {
    let form = format!(
        "username={}&password={}",
        form_encode(username),
        form_encode(password.expose())
    );
    let login = request(
        addr,
        "POST",
        "/api/v2/auth/login",
        &[("Content-Type", "application/x-www-form-urlencoded")],
        form.as_bytes(),
    )
    .map_err(|err| format!("login failed: {err}"))?;
    if login.status != 200 {
        return Ok(Login::Refused(login.status));
    }
    login
        .headers
        .iter()
        .filter(|(name, _)| name == "set-cookie")
        .find_map(|(_, value)| {
            value
                .split(';')
                .next()
                .and_then(|pair| pair.trim().strip_prefix("SID="))
                .map(str::to_owned)
        })
        .map(Login::Accepted)
        .ok_or_else(|| "login returned no session".to_owned())
}

/// Sign in to the WebUI API v2 compat layer and ask the daemon to shut down. The daemon stops
/// the session (persisting it) and then exits. Errors never contain the password.
pub fn shutdown(addr: SocketAddr, username: &str, password: &AdminPassword) -> Result<(), String> {
    let sid =
        match login(addr, username, password).map_err(|err| format!("{err} (for shutdown)"))? {
            Login::Accepted(sid) => sid,
            Login::Refused(status) => {
                return Err(format!("login for shutdown refused (HTTP {status})"));
            }
        };
    let cookie = format!("SID={sid}");
    let reply = request(
        addr,
        "POST",
        "/api/v2/app/shutdown",
        &[("Cookie", &cookie)],
        b"",
    )
    .map_err(|err| format!("shutdown request failed: {err}"))?;
    if reply.status == 200 {
        Ok(())
    } else {
        Err(format!("shutdown refused (HTTP {})", reply.status))
    }
}

/// `application/x-www-form-urlencoded` for one value.
fn form_encode(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(b).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{form_encode, parse_response};

    #[test]
    fn form_encoding_escapes_reserved_bytes() {
        assert_eq!(form_encode("a b&c=d+é"), "a%20b%26c%3Dd%2B%C3%A9");
        assert_eq!(form_encode("abc-._~09"), "abc-._~09");
    }

    #[test]
    fn parses_status_and_lowercased_headers() {
        let r = parse_response(b"HTTP/1.1 200 OK\r\nSet-Cookie: SID=x; Path=/\r\n\r\nOk.").unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.headers[0], ("set-cookie".into(), "SID=x; Path=/".into()));
        assert!(parse_response(b"garbage").is_none());
    }
}
