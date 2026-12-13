//! A small IRC client for announce channels.
//!
//! It registers (PASS, NICK, USER, optional SASL PLAIN), identifies with
//! NickServ, sends the network's connect commands (invite requests), joins the
//! channels, answers PING, rejoins on KICK and reconnects with backoff. Every
//! channel PRIVMSG is passed on as an [`Announce`].

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use parking_lot::Mutex;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use super::models::{IrcNetwork, NetworkStatus};

/// A channel message, handed to the announce parser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Announce {
    pub network_id: String,
    pub channel: String,
    pub nick: String,
    pub text: String,
}

/// One parsed IRC protocol line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    /// Nick (or server name) from the prefix.
    pub source: Option<String>,
    pub command: String,
    pub params: Vec<String>,
}

impl Message {
    /// Parse a line without its CRLF. IRCv3 tags are dropped.
    pub fn parse(line: &str) -> Option<Self> {
        let mut rest = line.trim_end_matches(['\r', '\n']);
        if let Some(r) = rest.strip_prefix('@') {
            rest = r.split_once(' ')?.1.trim_start();
        }
        let mut source = None;
        if let Some(r) = rest.strip_prefix(':') {
            let (prefix, r) = r.split_once(' ')?;
            source = Some(prefix.split('!').next().unwrap_or(prefix).to_string());
            rest = r.trim_start();
        }
        let (command, mut rest) = match rest.split_once(' ') {
            Some((c, r)) => (c, r),
            None => (rest, ""),
        };
        if command.is_empty() {
            return None;
        }
        let mut params = Vec::new();
        loop {
            rest = rest.trim_start_matches(' ');
            if rest.is_empty() {
                break;
            }
            if let Some(trailing) = rest.strip_prefix(':') {
                params.push(trailing.to_string());
                break;
            }
            match rest.split_once(' ') {
                Some((p, r)) => {
                    params.push(p.to_string());
                    rest = r;
                }
                None => {
                    params.push(rest.to_string());
                    break;
                }
            }
        }
        Some(Self {
            source,
            command: command.to_ascii_uppercase(),
            params,
        })
    }
}

/// Remove CR, LF and NUL so a configured value can't inject a second command.
fn sanitize(s: &str) -> String {
    s.chars()
        .filter(|c| !matches!(c, '\r' | '\n' | '\0'))
        .collect()
}

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

async fn connect(network: &IrcNetwork) -> anyhow::Result<Box<dyn Stream>> {
    let tcp = tokio::time::timeout(
        Duration::from_secs(30),
        TcpStream::connect((network.server.as_str(), network.port)),
    )
    .await
    .map_err(|_| anyhow::anyhow!("connect timed out"))??;
    tcp.set_nodelay(true).ok();
    if !network.tls {
        return Ok(Box::new(tcp));
    }
    tls_wrap(network, tcp).await
}

#[cfg(feature = "default-tls")]
async fn tls_wrap(network: &IrcNetwork, tcp: TcpStream) -> anyhow::Result<Box<dyn Stream>> {
    let connector = native_tls::TlsConnector::builder()
        .danger_accept_invalid_certs(network.tls_skip_verify)
        .danger_accept_invalid_hostnames(network.tls_skip_verify)
        .build()?;
    let connector = tokio_native_tls::TlsConnector::from(connector);
    let stream = connector.connect(&network.server, tcp).await?;
    Ok(Box::new(stream))
}

#[cfg(not(feature = "default-tls"))]
async fn tls_wrap(_network: &IrcNetwork, _tcp: TcpStream) -> anyhow::Result<Box<dyn Stream>> {
    anyhow::bail!("IRC over TLS needs the default-tls feature in this build")
}

/// Run one network until `cancel` fires, reconnecting on every failure.
pub async fn run_network(
    network: IrcNetwork,
    announces: mpsc::Sender<Announce>,
    status: Arc<Mutex<NetworkStatus>>,
    cancel: CancellationToken,
) {
    let mut backoff = Duration::from_secs(5);
    loop {
        info!(network = %network.id, server = %network.server, port = network.port, "IRC connecting");
        let started = std::time::Instant::now();
        let result = tokio::select! {
            _ = cancel.cancelled() => return,
            r = session(&network, &announces, &status) => r,
        };
        {
            let mut s = status.lock();
            s.connected = false;
            s.joined.clear();
            if let Err(e) = &result {
                s.last_error = Some(format!("{e:#}"));
            }
        }
        match result {
            Ok(()) => info!(network = %network.id, "IRC connection closed"),
            Err(e) => {
                warn!(network = %network.id, error = %format!("{e:#}"), "IRC connection failed")
            }
        }
        // A connection that lasted a while resets the backoff.
        if started.elapsed() > Duration::from_secs(300) {
            backoff = Duration::from_secs(5);
        }
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = tokio::time::sleep(backoff) => {}
        }
        backoff = (backoff * 2).min(Duration::from_secs(300));
    }
}

/// Lines we send go through a queue drained at the network's rate limit.
struct Writer {
    tx: mpsc::UnboundedSender<String>,
}

impl Writer {
    fn send(&self, line: impl AsRef<str>) {
        let _ = self.tx.send(sanitize(line.as_ref()));
    }
}

async fn session(
    network: &IrcNetwork,
    announces: &mpsc::Sender<Announce>,
    status: &Arc<Mutex<NetworkStatus>>,
) -> anyhow::Result<()> {
    let stream = connect(network).await?;
    let (read, mut write) = tokio::io::split(stream);
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let gap = Duration::from_millis(network.rate_limit_ms);
    let writer_task = async move {
        while let Some(line) = rx.recv().await {
            debug!(line = %redact_line(&line), "IRC >");
            write.write_all(line.as_bytes()).await?;
            write.write_all(b"\r\n").await?;
            write.flush().await?;
            if !gap.is_zero() {
                tokio::time::sleep(gap).await;
            }
        }
        anyhow::Ok(())
    };
    let w = Writer { tx };
    let reader_task = read_loop(network, read, &w, announces, status);
    tokio::select! {
        r = writer_task => r,
        r = reader_task => r,
    }
}

/// Hide passwords from debug logs.
fn redact_line(line: &str) -> String {
    let upper = line.to_ascii_uppercase();
    if upper.starts_with("PASS ")
        || upper.starts_with("AUTHENTICATE ") && !upper.starts_with("AUTHENTICATE PLAIN")
        || upper.contains("IDENTIFY")
        || upper.starts_with("JOIN ") && line.split(' ').count() > 2
    {
        let cmd = line.split(' ').next().unwrap_or("");
        format!("{cmd} <redacted>")
    } else {
        line.to_string()
    }
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

async fn read_loop(
    network: &IrcNetwork,
    read: impl AsyncRead + Unpin,
    w: &Writer,
    announces: &mpsc::Sender<Announce>,
    status: &Arc<Mutex<NetworkStatus>>,
) -> anyhow::Result<()> {
    let mut nick = network.nick.clone();
    let user = network.user.clone().unwrap_or_else(|| network.nick.clone());
    let realname = network.realname.clone().unwrap_or_else(|| "rtbit".into());
    let sasl = network.sasl && network.nickserv_password.is_some();

    if sasl {
        w.send("CAP REQ :sasl");
    }
    if let Some(pass) = &network.server_password {
        w.send(format!("PASS {pass}"));
    }
    w.send(format!("NICK {nick}"));
    w.send(format!("USER {user} 0 * :{realname}"));

    let mut lines = BufReader::new(read).lines();
    let mut pinged = false;
    loop {
        let line = match tokio::time::timeout(Duration::from_secs(240), lines.next_line()).await {
            Ok(r) => match r? {
                Some(l) => l,
                None => return Ok(()),
            },
            Err(_) if !pinged => {
                // Quiet for a while: check the link is still up.
                w.send("PING :rtbit");
                pinged = true;
                continue;
            }
            Err(_) => anyhow::bail!("no reply from server for 8 minutes"),
        };
        pinged = false;
        status.lock().last_line_at = Some(now_unix());
        let Some(msg) = Message::parse(&line) else {
            continue;
        };
        let p = |i: usize| msg.params.get(i).map(String::as_str).unwrap_or("");
        match msg.command.as_str() {
            "PING" => w.send(format!("PONG :{}", p(0))),
            "CAP" if p(1).eq_ignore_ascii_case("ACK") && p(2).contains("sasl") => {
                w.send("AUTHENTICATE PLAIN");
            }
            "CAP" if p(1).eq_ignore_ascii_case("NAK") => {
                warn!(network = %network.id, "server refused SASL");
                w.send("CAP END");
            }
            "AUTHENTICATE" if p(0) == "+" => {
                let pass = network.nickserv_password.as_deref().unwrap_or("");
                let payload = format!("{nick}\0{nick}\0{pass}");
                let encoded = base64::engine::general_purpose::STANDARD.encode(payload);
                // Payloads over 400 bytes are split; ours never are in practice.
                for chunk in encoded.as_bytes().chunks(400) {
                    w.send(format!(
                        "AUTHENTICATE {}",
                        std::str::from_utf8(chunk).unwrap_or("")
                    ));
                }
                if encoded.len() % 400 == 0 {
                    w.send("AUTHENTICATE +");
                }
            }
            "903" => w.send("CAP END"),
            "902" | "904" | "905" | "906" => {
                warn!(network = %network.id, code = %msg.command, "SASL authentication failed");
                status.lock().last_error = Some(format!("SASL failed ({})", msg.command));
                w.send("CAP END");
            }
            "433" | "437" => {
                // Nick in use before registration completes.
                nick.push('_');
                w.send(format!("NICK {nick}"));
            }
            "001" => {
                info!(network = %network.id, nick = %nick, "IRC registered");
                {
                    let mut s = status.lock();
                    s.connected = true;
                    s.last_error = None;
                }
                if !sasl && let Some(pass) = &network.nickserv_password {
                    w.send(format!("PRIVMSG NickServ :IDENTIFY {pass}"));
                }
                for cmd in &network.connect_commands {
                    let cmd = cmd.trim().trim_start_matches('/');
                    if !cmd.is_empty() {
                        w.send(cmd);
                    }
                }
                for c in &network.channels {
                    join(w, &c.name, c.key.as_deref());
                }
            }
            "JOIN" if msg.source.as_deref() == Some(nick.as_str()) => {
                let chan = p(0).to_string();
                let mut s = status.lock();
                if !s.joined.iter().any(|j| j.eq_ignore_ascii_case(&chan)) {
                    s.joined.push(chan);
                }
            }
            "PART" if msg.source.as_deref() == Some(nick.as_str()) => {
                status
                    .lock()
                    .joined
                    .retain(|j| !j.eq_ignore_ascii_case(p(0)));
            }
            "KICK" if p(1).eq_ignore_ascii_case(&nick) => {
                let chan = p(0).to_string();
                warn!(network = %network.id, channel = %chan, "kicked; rejoining");
                status
                    .lock()
                    .joined
                    .retain(|j| !j.eq_ignore_ascii_case(&chan));
                if let Some(c) = network
                    .channels
                    .iter()
                    .find(|c| c.name.eq_ignore_ascii_case(&chan))
                {
                    join(w, &c.name, c.key.as_deref());
                }
            }
            "INVITE" => {
                // Join only channels we are configured for; an invite bot
                // answers our connect command with one of these.
                if let Some(c) = network
                    .channels
                    .iter()
                    .find(|c| c.name.eq_ignore_ascii_case(p(1)))
                {
                    join(w, &c.name, c.key.as_deref());
                }
            }
            "PRIVMSG" | "NOTICE" => {
                let target = p(0);
                if !target.starts_with(['#', '&', '+', '!']) {
                    continue;
                }
                let Some(source) = msg.source.clone() else {
                    continue;
                };
                let a = Announce {
                    network_id: network.id.clone(),
                    channel: target.to_string(),
                    nick: source,
                    text: p(1).to_string(),
                };
                if announces.send(a).await.is_err() {
                    return Ok(());
                }
            }
            "ERROR" => anyhow::bail!("server closed the link: {}", p(0)),
            "471" | "473" | "474" | "475" => {
                let err = format!("cannot join {}: {}", p(1), p(2));
                warn!(network = %network.id, "{err}");
                status.lock().last_error = Some(err);
            }
            _ => {}
        }
    }
}

fn join(w: &Writer, channel: &str, key: Option<&str>) {
    match key {
        Some(k) if !k.is_empty() => w.send(format!("JOIN {channel} {k}")),
        _ => w.send(format!("JOIN {channel}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autobrr::models::IrcChannel;
    use tokio::io::AsyncBufReadExt;
    use tokio::net::TcpListener;

    #[test]
    fn parses_messages() {
        let m = Message::parse(":Bot!bot@host PRIVMSG #announce :New: X [Y]").unwrap();
        assert_eq!(m.source.as_deref(), Some("Bot"));
        assert_eq!(m.command, "PRIVMSG");
        assert_eq!(m.params, vec!["#announce", "New: X [Y]"]);

        let m = Message::parse("PING :irc.example").unwrap();
        assert_eq!(m.source, None);
        assert_eq!(m.params, vec!["irc.example"]);

        let m = Message::parse("@time=2026 :srv 001 me :Welcome").unwrap();
        assert_eq!(m.command, "001");
        assert_eq!(m.params, vec!["me", "Welcome"]);

        let m = Message::parse(":srv CAP * ACK :sasl").unwrap();
        assert_eq!(m.params, vec!["*", "ACK", "sasl"]);
        assert!(Message::parse("").is_none());
    }

    #[test]
    fn sanitize_strips_line_breaks() {
        assert_eq!(sanitize("JOIN #a\r\nQUIT"), "JOIN #aQUIT");
    }

    #[test]
    fn redacts_secrets() {
        assert_eq!(redact_line("PASS hunter2"), "PASS <redacted>");
        assert_eq!(
            redact_line("PRIVMSG NickServ :IDENTIFY hunter2"),
            "PRIVMSG <redacted>"
        );
        assert_eq!(redact_line("JOIN #a key"), "JOIN <redacted>");
        assert_eq!(redact_line("JOIN #a"), "JOIN #a");
    }

    /// Drive the client against a scripted server: registration, NickServ,
    /// connect command, invite-driven join, PING and an announce.
    #[tokio::test]
    async fn talks_to_a_server() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let network = IrcNetwork {
            id: "net".into(),
            name: "Net".into(),
            enabled: true,
            server: "127.0.0.1".into(),
            port,
            tls: false,
            tls_skip_verify: false,
            nick: "me".into(),
            user: None,
            realname: None,
            server_password: None,
            nickserv_password: Some("secret".into()),
            sasl: false,
            connect_commands: vec!["PRIVMSG Inviter :!invite me key".into()],
            channels: vec![IrcChannel {
                name: "#announce".into(),
                key: None,
            }],
            rate_limit_ms: 0,
        };

        let server = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let (r, mut w) = sock.into_split();
            let mut lines = BufReader::new(r).lines();
            let mut seen = Vec::new();
            // NICK, USER
            for _ in 0..2 {
                seen.push(lines.next_line().await.unwrap().unwrap());
            }
            w.write_all(b":srv 001 me :Welcome\r\n").await.unwrap();
            // IDENTIFY, invite command, JOIN
            for _ in 0..3 {
                seen.push(lines.next_line().await.unwrap().unwrap());
            }
            w.write_all(b":Inviter!i@h INVITE me #announce\r\n")
                .await
                .unwrap();
            seen.push(lines.next_line().await.unwrap().unwrap());
            w.write_all(b":me!m@h JOIN #announce\r\nPING :abc\r\n")
                .await
                .unwrap();
            seen.push(lines.next_line().await.unwrap().unwrap());
            w.write_all(b":Bot!b@h PRIVMSG #announce :\x02New\x02 release\r\n")
                .await
                .unwrap();
            // Hold the socket open until the client is cancelled.
            let _ = lines.next_line().await;
            seen
        });

        let (tx, mut rx) = mpsc::channel(8);
        let status = Arc::new(Mutex::new(NetworkStatus::default()));
        let cancel = CancellationToken::new();
        let client = tokio::spawn(run_network(network, tx, status.clone(), cancel.clone()));

        let a = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(a.channel, "#announce");
        assert_eq!(a.nick, "Bot");
        assert_eq!(a.text, "\x02New\x02 release");
        {
            let s = status.lock();
            assert!(s.connected);
            assert_eq!(s.joined, vec!["#announce"]);
        }
        cancel.cancel();
        client.await.unwrap();
        let seen = server.await.unwrap();
        assert_eq!(
            seen,
            vec![
                "NICK me",
                "USER me 0 * :rtbit",
                "PRIVMSG NickServ :IDENTIFY secret",
                "PRIVMSG Inviter :!invite me key",
                "JOIN #announce",
                "JOIN #announce",
                "PONG :abc",
            ]
        );
    }
}
