use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    collections::HashSet,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    num::NonZeroU32,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, bail};
use clap::{
    ArgAction, CommandFactory, FromArgMatches, Parser, ValueEnum, builder::BoolishValueParser,
};
use clap_complete::Shell;
use librqbit_dualstack_sockets::TcpListener;
use librtbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, Api, ConnectionOptions,
    CreateTorrentOptions, ListOnlyResponse, ListenerMode, ListenerOptions, PeerConnectionOptions,
    Session, SessionOptions, SessionPersistenceConfig, TorrentStatsState, dht,
    http_api::{
        HttpApi, HttpApiOptions,
        auth::CredentialStore,
        indexarr_config::{IndexarrConfig, IndexarrStore},
    },
    librtbit_spawn,
    limits::LimitsConfig,
    storage::{
        StorageFactory, StorageFactoryExt,
        filesystem::{FilesystemStorageFactory, MmapFilesystemStorageFactory},
    },
    tracing_subscriber_config_utils::{
        InitLoggingOptions, InitLoggingResult, LogFormat, LogRotation, init_logging,
    },
};
use size_format::SizeFormatterBinary as SF;
use tokio_util::sync::CancellationToken;

mod config_file;
mod daemon_state;
mod duration_arg;
use tracing::{debug, debug_span, error, info, trace_span, warn};

#[derive(Debug, Clone, Copy, ValueEnum)]
enum LogFormatArg {
    Text,
    Json,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum LogRotationArg {
    Never,
    Hourly,
    Daily,
}

impl From<LogFormatArg> for LogFormat {
    fn from(value: LogFormatArg) -> Self {
        match value {
            LogFormatArg::Text => LogFormat::Text,
            LogFormatArg::Json => LogFormat::Json,
        }
    }
}

impl From<LogRotationArg> for LogRotation {
    fn from(value: LogRotationArg) -> Self {
        match value {
            LogRotationArg::Never => LogRotation::Never,
            LogRotationArg::Hourly => LogRotation::Hourly,
            LogRotationArg::Daily => LogRotation::Daily,
        }
    }
}

/// Peer protocol encryption (MSE/PE), as given on the command line, in the
/// environment or in the config file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum EncryptionArg {
    /// Plaintext only. Incoming encrypted handshakes are closed.
    Disabled,
    /// Try encryption first and fall back to plaintext (default).
    Prefer,
    /// Encrypted connections only, in both directions.
    Required,
}

impl From<EncryptionArg> for librtbit::EncryptionMode {
    fn from(arg: EncryptionArg) -> Self {
        match arg {
            EncryptionArg::Disabled => Self::Disabled,
            EncryptionArg::Prefer => Self::Prefer,
            EncryptionArg::Required => Self::Required,
        }
    }
}

/// Peer transport, as given on the command line, in the environment or in
/// the config file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PeerTransportArg {
    /// TCP only.
    Tcp,
    /// uTP (BEP 29) only, over UDP on the listen port.
    Utp,
    /// TCP and uTP. Outgoing connections try TCP first, then uTP.
    Both,
}

impl From<PeerTransportArg> for librtbit::PeerTransport {
    fn from(arg: PeerTransportArg) -> Self {
        match arg {
            PeerTransportArg::Tcp => Self::Tcp,
            PeerTransportArg::Utp => Self::Utp,
            PeerTransportArg::Both => Self::Both,
        }
    }
}

/// Mixed-mode rate limiting, as given on the command line, in the
/// environment or in the config file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum MixedModeArg {
    /// Apply the session limits to every peer alike.
    PreferTcp,
    /// Hold TCP peers to their share of each limit while uTP peers are connected.
    PeerProportional,
}

impl From<MixedModeArg> for librtbit::MixedModeAlgorithm {
    fn from(arg: MixedModeArg) -> Self {
        match arg {
            MixedModeArg::PreferTcp => Self::PreferTcp,
            MixedModeArg::PeerProportional => Self::PeerProportional,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

#[cfg(not(target_os = "windows"))]
fn parse_umask(value: &str) -> anyhow::Result<libc::mode_t> {
    fn parse_oct_digit(d: u8) -> Option<libc::mode_t> {
        Some(match d {
            b'0' => 0,
            b'1' => 1,
            b'2' => 2,
            b'3' => 3,
            b'4' => 4,
            b'5' => 5,
            b'6' => 6,
            b'7' => 7,
            _ => return None,
        })
    }
    if value.len() != 3 {
        bail!("expected 3 octal digits (e.g. 022), got {value:?}")
    }
    let mut output = 0;
    for digit in value.as_bytes() {
        let digit = parse_oct_digit(*digit)
            .with_context(|| format!("expected 3 octal digits (e.g. 022), got {value:?}"))?;
        output = output * 8 + digit;
    }
    Ok(output)
}

#[derive(Parser)]
#[command(version, author, about)]
struct Opts {
    /// A TOML config file of non-secret settings. Command-line flags and environment variables
    /// take precedence over it. See `rtbit config dump`.
    #[arg(long, env = "RTBIT_CONFIG")]
    config: Option<PathBuf>,

    /// The console log level: trace, debug, info (default), warn or error.
    /// If RUST_LOG is set it takes precedence, e.g. RUST_LOG=librtbit=debug,info.
    #[arg(value_enum, short = 'v', env = "RTBIT_LOG_LEVEL_CONSOLE")]
    log_level: Option<LogLevel>,

    /// The log filename to also write to in addition to the console.
    #[arg(long = "log-file", env = "RTBIT_LOG_FILE")]
    log_file: Option<String>,

    /// The RUST_LOG-style filter for the log file (see --log-file).
    /// Defaults to info, so the file does not fill up with librtbit debug output.
    /// Use e.g. "info,librtbit=debug" when debugging.
    #[arg(
        long = "log-file-rust-log",
        default_value = "info",
        env = "RTBIT_LOG_FILE_RUST_LOG"
    )]
    log_file_rust_log: String,

    /// The output format for the console and the log file: text (default) or json.
    #[arg(
        long = "log-format",
        value_enum,
        default_value = "text",
        env = "RTBIT_LOG_FORMAT"
    )]
    log_format: LogFormatArg,

    /// Roll the log file over: never (default, keep appending to one file), hourly or daily.
    /// A rolled file is named <log-file>.<date>, e.g. rtbit.log.2026-10-17.
    #[arg(
        long = "log-file-rotation",
        value_enum,
        default_value = "never",
        env = "RTBIT_LOG_FILE_ROTATION"
    )]
    log_file_rotation: LogRotationArg,

    /// With --log-file-rotation, keep only this many rolled log files and delete older ones.
    /// Keeps every rolled file if unset.
    #[arg(long = "log-file-max-files", env = "RTBIT_LOG_FILE_MAX_FILES")]
    log_file_max_files: Option<usize>,

    /// How long to wait for a graceful shutdown after SIGINT/SIGTERM (on Windows: Ctrl+C,
    /// Ctrl+Break, console close, logoff or shutdown) before exiting anyway,
    /// e.g. 30s. A second signal exits immediately. Gives session state a chance to flush.
    #[arg(
        long = "shutdown-timeout",
        value_parser = duration_arg::parse_duration,
        default_value = "20s",
        env = "RTBIT_SHUTDOWN_TIMEOUT"
    )]
    shutdown_timeout: Duration,

    /// The interval to poll trackers, e.g. 30s.
    /// Trackers send the refresh interval when we connect to them. Often this is
    /// pretty big, e.g. 30 minutes. This can force a certain value.
    #[arg(short = 'i', long = "tracker-refresh-interval", value_parser = duration_arg::parse_duration, env="RTBIT_TRACKER_REFRESH_INTERVAL")]
    force_tracker_interval: Option<Duration>,

    /// The listen address for HTTP API.
    ///
    /// This option will be ignored if rtbit is passed a socket by systemd via socket activation.
    ///
    /// Otherwise, if not set, "rtbit server" will listen on 127.0.0.1:3030, and "rtbit download"
    /// will listen on an ephemeral port that it will print.
    #[arg(long = "http-api-listen-addr", env = "RTBIT_HTTP_API_LISTEN_ADDR")]
    http_api_listen_addr: Option<SocketAddr>,

    /// Allow creating torrents via HTTP API
    #[arg(long = "http-api-allow-create", env = "RTBIT_HTTP_API_ALLOW_CREATE")]
    http_api_allow_create: bool,

    /// Set this flag if you want to use tokio's single threaded runtime.
    /// It MAY perform better, but the main purpose is easier debugging, as time
    /// profilers work better with this one.
    #[arg(short, long, env = "RTBIT_SINGLE_THREAD_RUNTIME")]
    single_thread_runtime: bool,

    #[arg(long = "disable-dht", env = "RTBIT_DHT_DISABLE")]
    disable_dht: bool,

    /// Set this to disable DHT reading and storing it's state.
    /// For now this is a useful workaround if you want to launch multiple rtbit instances,
    /// otherwise DHT port will conflict.
    #[arg(
        long = "disable-dht-persistence",
        env = "RTBIT_DHT_PERSISTENCE_DISABLE"
    )]
    disable_dht_persistence: bool,

    /// Where to store the DHT routing table. Defaults to the platform cache directory, or
    /// `dht.json` in the session persistence folder when there is none.
    #[arg(
        long = "dht-persistence-filename",
        env = "RTBIT_DHT_PERSISTENCE_FILENAME"
    )]
    dht_persistence_filename: Option<PathBuf>,

    /// How often to write DHT routing table to disk, e.g. 60s, 5m, 10m.
    /// Default is 60s. Higher values reduce disk I/O at the cost of potentially losing
    /// more DHT state if the process crashes.
    #[arg(long = "dht-dump-interval", value_parser = duration_arg::parse_duration, env = "RTBIT_DHT_DUMP_INTERVAL")]
    dht_dump_interval: Option<Duration>,

    /// Set DHT bootstrap addrs
    /// A comma separated list of host:port or ip:port
    #[arg(long = "dht-bootstrap-addrs", env = "RTBIT_DHT_BOOTSTRAP")]
    dht_bootstrap_addrs: Option<String>,

    /// The connect timeout, e.g. 1s, 1.5s, 100ms etc.
    #[arg(long = "peer-connect-timeout", value_parser = duration_arg::parse_duration, default_value="2s", env="RTBIT_PEER_CONNECT_TIMEOUT")]
    peer_connect_timeout: Duration,

    /// The timeout for read() and write() operations, e.g. 1s, 1.5s, 100ms etc.
    #[arg(long = "peer-read-write-timeout" , value_parser = duration_arg::parse_duration, default_value="10s", env="RTBIT_PEER_READ_WRITE_TIMEOUT")]
    peer_read_write_timeout: Duration,

    /// The maximum number of connected peers per torrent.
    #[arg(long = "peer-limit", env = "RTBIT_PEER_LIMIT")]
    peer_limit: Option<usize>,

    /// How many threads to spawn for the executor.
    #[arg(short = 't', long, env = "RTBIT_RUNTIME_WORKER_THREADS")]
    worker_threads: Option<usize>,

    /// Disable listening for incoming connections over TCP. Note that outgoing connections
    /// can still be made (--disable-tcp-connect to disable).
    #[arg(long = "disable-tcp-listen", env = "RTBIT_TCP_LISTEN_DISABLE")]
    disable_tcp_listen: bool,

    /// Disable outgoing connections over TCP.
    /// Note that listening over TCP for incoming connections is enabled by default
    /// (--disable-tcp-listen to disable).
    #[arg(long = "disable-tcp-connect", env = "RTBIT_TCP_CONNECT_DISABLE")]
    disable_tcp_connect: bool,

    /// Enable to listen and connect over uTP as well as TCP. Kept for old
    /// scripts; same as `--peer-transport both`, which wins when both are given.
    #[arg(
        long = "experimental-enable-utp-listen",
        env = "RTBIT_EXPERIMENTAL_UTP_LISTEN_ENABLE",
        hide = true
    )]
    enable_utp_listen: bool,

    /// Peer transport: tcp, utp (BEP 29) or both. uTP listens on UDP at the
    /// listen port; the DHT keeps its own socket. With a proxy set, uTP is
    /// turned off, as the proxy only carries TCP. When given, this replaces
    /// --disable-tcp-listen and --disable-tcp-connect. Default: tcp.
    #[arg(long = "peer-transport", env = "RTBIT_PEER_TRANSPORT", value_enum)]
    peer_transport: Option<PeerTransportArg>,

    /// How TCP and uTP peers share the rate limits when both are connected:
    /// prefer-tcp applies the limits to all peers alike; peer-proportional
    /// also holds TCP peers to their share of each limit, so uTP is not
    /// starved. Default: prefer-tcp.
    #[arg(long = "mixed-mode", env = "RTBIT_MIXED_MODE", value_enum)]
    mixed_mode: Option<MixedModeArg>,

    /// The port to listen for incoming connections (applies to both TCP and uTP).
    ///
    /// Defaults to 4240 for the server, and an ephemeral port for "rtbit download / rtbit share".
    #[arg(long = "listen-port", env = "RTBIT_LISTEN_PORT")]
    listen_port: Option<u16>,

    /// The port to advertise to trackers and DHT.
    ///
    /// If not set, will be the same as listen-port.
    #[arg(long = "announce-port", env = "RTBIT_ANNOUNCE_PORT")]
    announce_port: Option<u16>,

    /// What's the IP to listen on. Default is to listen on all interfaces on IPv4 and IPv6.
    #[arg(long = "listen-ip", default_value = "::", env = "RTBIT_LISTEN_IP")]
    listen_ip: IpAddr,

    /// By default, rtbit will try to publish LISTEN_PORT through UPnP on your router.
    /// This can disable it.
    #[arg(
        long = "disable-upnp-port-forward",
        env = "RTBIT_UPNP_PORT_FORWARD_DISABLE"
    )]
    disable_upnp_port_forward: bool,

    /// Peer protocol encryption (MSE/PE): disabled, prefer or required. A change
    /// made while running applies to new connections only; existing
    /// connections keep the mode they were made with.
    #[arg(
        long = "encryption",
        env = "RTBIT_ENCRYPTION",
        value_enum,
        default_value = "prefer"
    )]
    encryption: EncryptionArg,

    /// Start with the peer listener, DHT and LSD flags as given, ignoring the
    /// network settings saved from the web UI. The saved values are kept, so
    /// the web UI can still show, fix or reset them.
    #[arg(long = "ignore-saved-network", env = "RTBIT_IGNORE_SAVED_NETWORK")]
    ignore_saved_network: bool,

    /// If set, will run a UPnP Media server on RTBIT_HTTP_API_LISTEN_ADDR.
    #[arg(long = "enable-upnp-server", env = "RTBIT_UPNP_SERVER_ENABLE")]
    enable_upnp_server: bool,

    /// UPnP server name that would be displayed on devices in your network.
    #[arg(
        long = "upnp-server-friendly-name",
        env = "RTBIT_UPNP_SERVER_FRIENDLY_NAME"
    )]
    upnp_server_friendly_name: Option<String>,
    /// What network device to bind to for DHT, BT-UDP, BT-TCP, trackers and LSD.
    /// On OSX will use IP(V6)_BOUND_IF, on Linux will use SO_BINDTODEVICE.
    ///
    /// Not supported on Windows (will error if you try to use it).
    #[arg(long = "bind-device", env = "RTBIT_BIND_DEVICE")]
    bind_device_name: Option<String>,

    /// Anonymous mode: hide the client name and id from peers and refuse
    /// direct peer connections (use with --socks-url). Can be changed at
    /// runtime from the web UI or API.
    #[arg(long = "anonymous-mode", env = "RTBIT_ANONYMOUS_MODE")]
    anonymous_mode: bool,

    /// Force IPv4 only.
    #[arg(long = "ipv4-only", env = "RTBIT_IPV4_ONLY")]
    ipv4_only: bool,

    #[command(subcommand)]
    subcommand: SubCommand,

    /// How many maximum blocking tokio threads to spawn to process disk reads/writes.
    /// This will indicate how many parallel reads/writes can happen at a moment in time.
    /// The higher the number, the more the memory usage.
    #[arg(
        long = "max-blocking-threads",
        default_value = "8",
        env = "RTBIT_RUNTIME_MAX_BLOCKING_THREADS"
    )]
    max_blocking_threads: u16,

    /// Use mmap (file-backed) for storage. Any advantages are questionable and unproven.
    /// If you use it, you know what you are doing.
    #[arg(long)]
    experimental_mmap_storage: bool,

    /// Only read existing payload files. This disables payload creation,
    /// resizing, writes, and deletion while still allowing verification and seeding.
    #[arg(
        long = "storage-read-only",
        env = "RTBIT_STORAGE_READ_ONLY",
        conflicts_with = "experimental_mmap_storage"
    )]
    storage_read_only: bool,

    /// If set will use socks5 proxy for all outgoing connections.
    /// The format is socks5://[username:password]@host:port
    ///
    /// You may also want to disable incoming connections via --disable-tcp-listen.
    #[arg(long, env = "RTBIT_SOCKS_PROXY_URL")]
    socks_url: Option<String>,

    /// How many torrents can be initializing (rehashing) at the same time
    #[arg(long, default_value = "2", env = "RTBIT_CONCURRENT_INIT_LIMIT")]
    concurrent_init_limit: usize,

    /// Cap the combined disk read rate of torrent checks, in MiB/s (default unlimited)
    #[arg(long, env = "RTBIT_RECHECK_READ_MIBPS")]
    recheck_read_mibps: Option<u64>,

    /// Set the process umask to this value.
    ///
    /// Default is inherited from your environment (usually 022).
    /// This will affect the file mode of created files.
    ///
    /// Read more at https://man7.org/linux/man-pages/man2/umask.2.html
    #[cfg(not(target_os = "windows"))]
    #[arg(long, env = "RTBIT_UMASK", value_parser=parse_umask)]
    umask: Option<libc::mode_t>,

    /// Disable uploading entirely. If this is set, rtbit won't share piece availability
    /// and will disconnect on download request.
    ///
    /// Might be useful e.g. if rtbit upload consumes all your upload bandwidth and interferes
    /// with your other Internet usage.
    #[arg(long, env = "RTBIT_DISABLE_UPLOAD")]
    disable_upload: bool,

    /// Limit download speed to bytes-per-second.
    #[arg(long = "ratelimit-download", env = "RTBIT_RATELIMIT_DOWNLOAD")]
    ratelimit_download_bps: Option<NonZeroU32>,

    /// Limit upload speed to bytes-per-second.
    #[arg(long = "ratelimit-upload", env = "RTBIT_RATELIMIT_UPLOAD")]
    ratelimit_upload_bps: Option<NonZeroU32>,

    /// Downloads a p2p blocklist from this url and blocks connections from/to those peers.
    /// Supports file:/// and http(s):// URLs. Format is newline-delimited "name:start_ip-end_ip"
    /// E.g. https://github.com/Naunter/BT_BlockLists/raw/refs/heads/master/bt_blocklists.gz
    #[arg(long, env = "RTBIT_BLOCKLIST_URL")]
    blocklist_url: Option<String>,

    /// Downloads a p2p allowlist from this url and blocks ALL connections BUT from/to those peers.
    /// Supports file:/// and http(s):// URLs. Format is newline-delimited "name:start_ip-end_ip"
    /// E.g. https://github.com/Naunter/BT_BlockLists/raw/refs/heads/master/bt_blocklists.gz
    #[arg(long, env = "RTBIT_ALLOWLIST_URL")]
    allowlist_url: Option<String>,

    /// Hosts or IPs that server-side URL fetches (torrent URL adds, RSS, blocklists) may reach
    /// even when they resolve to a private, loopback or link-local address. Comma-separated.
    #[arg(long, env = "RTBIT_FETCH_ALLOWLIST", value_delimiter = ',')]
    fetch_allowlist: Vec<String>,

    /// The filename with tracker URLs to always use for each torrent. Newline-delimited.
    #[arg(long, env = "RTBIT_TRACKERS_FILENAME")]
    trackers_filename: Option<String>,

    /// Disable local peer discovery (LSD). By default rtbit will announce torrents to LAN.
    #[arg(long = "disable-lsd", env = "RTBIT_LSD_DISABLE")]
    disable_local_peer_discovery: bool,

    /// Disable trackers (for debugging DHT, LSD and --initial-peers)
    #[arg(long = "disable-trackers", env = "RTBIT_TRACKERS_DISABLE")]
    disable_trackers: bool,

    /// Browse torrents from an external Indexarr instance. Needs --indexarr-url.
    /// Accepts true/false, yes/no, on/off or 1/0 (also via RTBIT_INDEXARR_ENABLED).
    #[arg(
        long = "indexarr-enabled",
        env = "RTBIT_INDEXARR_ENABLED",
        action = ArgAction::SetTrue,
        value_parser = BoolishValueParser::new(),
    )]
    indexarr_enabled: bool,

    /// Base URL of the Indexarr instance, e.g. http://indexarr:8080. Used with --indexarr-enabled.
    #[arg(long = "indexarr-url", env = "RTBIT_INDEXARR_URL")]
    indexarr_url: Option<String>,

    /// API key sent to Indexarr. Used with --indexarr-enabled.
    #[arg(long = "indexarr-api-key", env = "RTBIT_INDEXARR_API_KEY")]
    indexarr_api_key: Option<String>,

    #[arg(skip)]
    on_complete_config: Option<config_file::OnCompleteSection>,
}

/// Resolve the Indexarr browsing URL from the parsed options.
///
/// Returns `None` when Indexarr is disabled. When enabled, the URL must be present and be an
/// http(s) URL. Setting the URL or key without enabling Indexarr only logs a warning.
fn indexarr_url_from_opts(opts: &Opts) -> anyhow::Result<Option<String>> {
    let url = opts
        .indexarr_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if !opts.indexarr_enabled {
        if url.is_some() || opts.indexarr_api_key.is_some() {
            warn!(
                "Indexarr URL or API key is set but Indexarr is not enabled; \
                 pass --indexarr-enabled (RTBIT_INDEXARR_ENABLED=true) to use it"
            );
        }
        return Ok(None);
    }

    let url = url.context(
        "Indexarr is enabled but no URL is set; pass --indexarr-url (RTBIT_INDEXARR_URL)",
    )?;
    let parsed = url::Url::parse(url)
        .with_context(|| format!("invalid Indexarr URL {url:?}, expected e.g. http://host:8080"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        bail!(
            "invalid Indexarr URL {url:?}: scheme must be http or https, not {:?}",
            parsed.scheme()
        );
    }
    Ok(Some(url.to_owned()))
}

#[derive(Parser)]
struct ServerStartOptions {
    /// The output folder to write to. If not exists, it will be created.
    #[arg(env = "RTBIT_DOWNLOAD_FOLDER")]
    output_folder: String,

    #[arg(
        long = "disable-persistence",
        help = "Disable server persistence. It will not read or write its state to disk.",
        env = "RTBIT_SESSION_PERSISTENCE_DISABLE"
    )]
    /// Disable session persistence.
    disable_persistence: bool,

    /// The folder to store session data in. By default uses OS specific folder.
    /// If starts with postgres://, will use postgres as the backend instead of JSON file.
    #[arg(
        long = "persistence-location",
        env = "RTBIT_SESSION_PERSISTENCE_LOCATION"
    )]
    persistence_location: Option<String>,

    /// [Experimental] if set, will try to resume quickly after restart and skip checksumming.
    #[arg(long = "fastresume", env = "RTBIT_FASTRESUME")]
    fastresume: bool,

    /// Maximum denominator for fast resume probabilistic validation.
    /// Default: 50. Set to 0 to skip probabilistic validation entirely.
    /// Higher values check more pieces (stricter). Only meaningful with --fastresume.
    #[arg(
        long = "fastresume-validation-denom",
        env = "RTBIT_FASTRESUME_VALIDATION_DENOM"
    )]
    fastresume_validation_denom: Option<u32>,

    /// A folder to watch for added .torrent and .magnet files. It is added to the
    /// saved watch folder list (manage more at runtime through /session/watch_folders).
    #[arg(long = "watch-folder", env = "RTBIT_WATCH_FOLDER")]
    watch_folder: Option<String>,

    /// Move completed torrents to this folder. When a torrent finishes downloading,
    /// its files will be moved from the output folder to this folder, keeping the
    /// torrent's subfolder. Only torrents whose data is inside the download folder
    /// are moved: torrents created or shared from an existing path, or added onto
    /// data elsewhere, keep seeding in place.
    #[arg(long = "completed-folder", env = "RTBIT_COMPLETED_FOLDER")]
    completed_folder: Option<String>,
}

#[derive(Parser)]
struct ServerOpts {
    #[clap(subcommand)]
    subcommand: ServerSubcommand,
}

#[derive(Parser)]
enum ServerSubcommand {
    /// Start the server
    Start(ServerStartOptions),
}

#[derive(Parser)]
struct DownloadOpts {
    /// The filename or URL of the torrent. If URL, http/https/magnet are supported.
    torrent_path: Vec<String>,

    /// The output folder to write to. Defaults to current folder.
    #[arg(short = 'o', long)]
    output_folder: Option<String>,

    /// The sub folder within output folder to write to. Useful when you have
    /// a server running with output_folder configured, and don't want to specify
    /// the full path every time.
    #[arg(short = 's', long)]
    sub_folder: Option<String>,

    /// If set, only the file whose filename matching this regex will
    /// be downloaded
    #[arg(short = 'r', long = "filename-re")]
    only_files_matching_regex: Option<String>,

    /// Only list the torrent metadata contents, don't do anything else.
    #[arg(short, long)]
    list: bool,

    /// Set if you are ok to write on top of existing files
    #[arg(long)]
    overwrite: bool,

    /// Exit the program once the torrents complete download.
    #[arg(short = 'e', long)]
    exit_on_finish: bool,

    /// A comma-separated list of initial peers
    #[arg(long = "initial-peers", value_parser = parse_initial_peers)]
    initial_peers: Option<SocketAddrList>,

    /// Disable HTTP API entirely.
    #[arg(long = "disable-http-api")]
    disable_http_api: bool,
}

#[derive(Clone)]
struct SocketAddrList(Vec<SocketAddr>);

fn parse_initial_peers(s: &str) -> anyhow::Result<SocketAddrList> {
    let mut v = Vec::<SocketAddr>::new();
    for addr in s.split(',') {
        v.push(
            addr.parse()
                .ok()
                .with_context(|| format!("invalid address {addr}, expected host:port"))?,
        );
    }
    Ok(SocketAddrList(v))
}

#[derive(Parser)]
struct CompletionsOpts {
    /// The shell to generate completions for
    shell: Shell,
}

#[derive(Parser)]
struct ShareOpts {
    /// The path to create and share a torrent from
    path: String,

    /// Optional torrent name to use in the torrent file and magnet.
    #[arg(short = 'n', long)]
    name: Option<String>,

    /// Tracker URLs to share to (comma separated). Will append these to trackers from RTBIT_TRACKERS_FILENAME.
    #[arg(value_delimiter = ',', num_args = 0..32)]
    trackers: Vec<url::Url>,
}

#[derive(Parser)]
enum SubCommand {
    /// Start rtbit server with HTTP API.
    Server(ServerOpts),
    /// Create a torrent from a given path and announce it. Stateless.
    Share(ShareOpts),
    /// Download a single torrent, stateless.
    Download(DownloadOpts),
    /// Shell completions. eval "$(rtbit completions bash)"
    Completions(CompletionsOpts),
    /// Manage the HTTP API login credentials.
    Auth(AuthOpts),
    /// Inspect the effective configuration.
    Config(ConfigOpts),
    /// Run read-only diagnostics against saved session state.
    Diagnose(DiagnoseOpts),
}

#[derive(Parser)]
struct DiagnoseOpts {
    #[clap(subcommand)]
    subcommand: DiagnoseSubcommand,
}

#[derive(Parser)]
enum DiagnoseSubcommand {
    /// Report persisted torrents whose expected payload files are missing or the wrong size.
    Missing(DiagnoseMissingOpts),
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum DiagnoseOutput {
    Table,
    Json,
}

#[derive(Parser)]
struct DiagnoseMissingOpts {
    /// JSON persistence directory. Defaults to rtbit's normal session directory.
    #[arg(long)]
    persistence_location: Option<PathBuf>,
    /// Report output format.
    #[arg(long, value_enum, default_value = "table")]
    output: DiagnoseOutput,
}

#[derive(Parser)]
struct ConfigOpts {
    #[clap(subcommand)]
    subcommand: ConfigSubcommand,
}

#[derive(Parser)]
enum ConfigSubcommand {
    /// Print the effective settings as TOML, with the config file, environment and flags merged.
    /// Secrets are never printed, so the output is safe to share.
    Dump,
}

#[derive(Parser)]
struct AuthOpts {
    #[clap(subcommand)]
    subcommand: AuthSubcommand,
}

#[derive(Parser)]
enum AuthSubcommand {
    /// Replace the stored HTTP API username and password. Works even when the
    /// credentials file is corrupt. Restart a running server to pick up the change.
    ResetPassword(ResetPasswordOpts),
    /// Create the admin account only if no credentials exist yet, skipping the setup-token
    /// flow. The password is read from stdin, never from argv. Exits 0 when the account was
    /// created and 4 when credentials already exist (they are never changed).
    Provision(ResetPasswordOpts),
    /// Add or replace the read-only account, which can read the API but not change
    /// anything. The password is read from stdin. Restart a running server to pick it up.
    SetReadOnlyUser(ReadOnlyUserOpts),
    /// Remove the read-only account. Restart a running server to pick up the change.
    RemoveReadOnlyUser,
}

#[derive(Parser)]
struct ResetPasswordOpts {
    /// The username to store with the new password.
    #[arg(short = 'u', long)]
    username: String,
}

#[derive(Parser)]
struct ReadOnlyUserOpts {
    /// The read-only account's username. It must differ from the admin username.
    #[arg(short = 'u', long)]
    username: String,
}

/// Return the API listener socket passed to rtbit by systemd, if any.
///
/// An error indicates that the process was passed socket information by systemd, but we were unable
/// to parse and/or use it.
///
/// Returns `None` if this function has already been called or if no socket was provided by systemd.
#[cfg(target_os = "linux")]
fn api_socket_from_systemd() -> anyhow::Result<Option<TcpListener>> {
    use std::os::fd::{FromRawFd, OwnedFd, RawFd};
    use std::str::FromStr;
    use std::sync::atomic::{AtomicBool, Ordering};

    // Make sure we can only use the socket passed by systemd once.
    static ACTIVATED: AtomicBool = AtomicBool::new(false);
    if ACTIVATED.swap(true, Ordering::AcqRel) {
        return Ok(None);
    }

    /// Read and an environment variable as `T` using `FromStr`.
    fn parse_env<T: FromStr>(name: &str) -> anyhow::Result<Option<T>> {
        let Some(var) = std::env::var_os(name) else {
            return Ok(None);
        };
        let Some(var) = var.to_str() else {
            anyhow::bail!("environment variable {name} has an invalid utf8 value {var:?}")
        };
        let Ok(parsed) = var.parse() else {
            anyhow::bail!("failed to parse {var} as {}", std::any::type_name::<T>())
        };
        Ok(Some(parsed))
    }

    /// The first file descriptor passed by systemd, defined in <systemd/sd-daemon>.
    const SD_LISTEN_FDS_START: RawFd = 3;

    match parse_env::<u32>("LISTEN_PID")? {
        Some(pid) if pid == std::process::id() => {}
        _ => return Ok(None),
    };
    match parse_env("LISTEN_FDS")? {
        Some(1) => {}
        Some(0) | None => return Ok(None),
        Some(count) => anyhow::bail!("unexpected number of sockets {count} != 1"),
    }

    let listen_fd = unsafe { OwnedFd::from_raw_fd(SD_LISTEN_FDS_START) };
    Ok(Some(TcpListener::try_from(listen_fd)?))
}

fn main() -> anyhow::Result<()> {
    if std::env::var_os("RUST_BACKTRACE").is_none() {
        // SAFETY: called at program startup before any other threads are spawned.
        unsafe { std::env::set_var("RUST_BACKTRACE", "1") };
    }

    let matches = Opts::command().get_matches();
    let mut opts = Opts::from_arg_matches(&matches).unwrap_or_else(|e| e.exit());

    if let SubCommand::Completions(completions_opts) = &opts.subcommand {
        clap_complete::generate(
            completions_opts.shell,
            &mut Opts::command(),
            "rtbit",
            &mut io::stdout(),
        );
        return Ok(());
    }

    if let SubCommand::Auth(auth_opts) = &opts.subcommand {
        return run_auth_command(auth_opts);
    }

    if let Some(path) = opts.config.clone() {
        let file = config_file::load(&path)?;
        opts.on_complete_config = file.on_complete.clone();
        config_file::apply(&mut opts, &matches, &file)?;
    }

    if let SubCommand::Config(config_opts) = &opts.subcommand {
        return run_config_command(&opts, config_opts);
    }

    if let SubCommand::Diagnose(diagnose_opts) = &opts.subcommand {
        return run_diagnose_command(diagnose_opts);
    }

    #[cfg(not(target_os = "windows"))]
    if let Some(umask) = opts.umask {
        unsafe { libc::umask(umask) };
    }

    let mut rt_builder = match opts.single_thread_runtime {
        true => tokio::runtime::Builder::new_current_thread(),
        false => {
            let mut b = tokio::runtime::Builder::new_multi_thread();
            if let Some(e) = opts.worker_threads {
                b.worker_threads(e);
            }
            b
        }
    };

    let rt = rt_builder
        .enable_time()
        .enable_io()
        // the default is 512, it can get out of hand, as this program is CPU-bound on
        // hash checking.
        // note: we aren't using spawn_blocking() anymore, so this doesn't apply,
        // however I'm still messing around, so in case we do, let's block the number of
        // spawned threads.
        .max_blocking_threads(opts.max_blocking_threads as usize)
        .build()?;

    let token = tokio_util::sync::CancellationToken::new();
    let shutdown_complete = Arc::new(AtomicBool::new(false));
    let shutdown = GracefulShutdown {
        token: token.clone(),
        shutdown_complete: shutdown_complete.clone(),
        shutdown_timeout: opts.shutdown_timeout,
        triggered: Arc::new(AtomicBool::new(false)),
    };
    #[cfg(not(target_os = "windows"))]
    {
        use signal_hook::{consts::SIGINT, consts::SIGTERM, iterator::Signals};
        let mut signals = Signals::new([SIGINT, SIGTERM])?;
        std::thread::spawn(move || {
            while let Some(sig) = signals.forever().next() {
                shutdown.on_signal(&format!("signal {sig:?}"));
            }
        });
    }
    #[cfg(target_os = "windows")]
    {
        let _guard = rt.enter();
        // A process started without a console (the desktop app uses CREATE_NO_WINDOW) may not
        // get console-ctrl handlers. That only loses Ctrl+C handling, so it must not stop the
        // daemon from starting; the app stops it over HTTP. Logging is not set up yet: stderr.
        if let Err(e) = windows_ctrl::install(shutdown) {
            eprintln!("rtbit: warning: console control handlers unavailable: {e:#}");
        }
    }

    let result = rt.block_on(async_main(opts, token.clone()));
    shutdown_complete.store(true, Ordering::Release);
    match result.as_ref() {
        Err(e) if librtbit_core::spawn_utils::is_cancelled(e) => {
            info!("rtbit shut down: cancelled");
        }
        Err(e) => {
            error!("error running rtbit: {e:?}");
            // Also on stderr: the log may not be set up when start-up fails, and a managing
            // app captures stderr to explain why the daemon exited.
            eprintln!("rtbit: error: {e:#}");
        }
        Ok(_) => {}
    }
    rt.shutdown_timeout(Duration::from_secs(1));
    match result {
        Ok(_) => std::process::exit(0),
        // SIGTERM/SIGINT is the normal container shutdown path.  The signal
        // cancels the HTTP server, which is reported as an internal
        // cancellation error, but it must still produce a successful process
        // exit after the session has flushed its state.
        Err(e) if librtbit_core::spawn_utils::is_cancelled(&e) => std::process::exit(0),
        Err(e) if e.is::<daemon_state::AlreadyRunning>() => {
            eprintln!("rtbit: {e}");
            std::process::exit(daemon_state::EXIT_ALREADY_RUNNING)
        }
        Err(_) => std::process::exit(1),
    }
}

/// Shared by the Unix signal path and the Windows console-ctrl handler. The first event cancels
/// the shutdown token (the HTTP API stops, then the session saves its state) and arms a
/// watchdog that exits after `shutdown_timeout`; a second event exits at once.
#[derive(Clone)]
struct GracefulShutdown {
    token: CancellationToken,
    shutdown_complete: Arc<AtomicBool>,
    shutdown_timeout: Duration,
    triggered: Arc<AtomicBool>,
}

impl GracefulShutdown {
    fn on_signal(&self, what: &str) {
        if self.triggered.swap(true, Ordering::AcqRel) {
            warn!("received {what}, forcing shutdown");
            std::process::exit(1)
        }
        warn!(
            "received {what}, trying to shut down gracefully (timeout {:?})",
            self.shutdown_timeout
        );
        self.token.cancel();

        let shutdown_complete = self.shutdown_complete.clone();
        let shutdown_timeout = self.shutdown_timeout;
        std::thread::spawn(move || {
            std::thread::sleep(shutdown_timeout);
            if !shutdown_complete.load(Ordering::Acquire) {
                warn!(
                    "could not shut down within {:?}, killing myself",
                    shutdown_timeout
                );
                std::process::exit(1)
            }
        });
    }
}

/// Graceful stop on Windows: Ctrl+C, Ctrl+Break, console close and system shutdown/logoff all
/// cancel the same token the Unix SIGINT/SIGTERM path does.
#[cfg(target_os = "windows")]
mod windows_ctrl {
    use super::GracefulShutdown;
    use tokio::signal::windows;

    /// Must be called inside the runtime context. Registration happens synchronously, so the
    /// handlers are live before `async_main` starts.
    pub(super) fn install(shutdown: GracefulShutdown) -> anyhow::Result<()> {
        let mut ctrl_c = windows::ctrl_c()?;
        let mut ctrl_break = windows::ctrl_break()?;
        let mut ctrl_close = windows::ctrl_close()?;
        let mut ctrl_shutdown = windows::ctrl_shutdown()?;
        let mut ctrl_logoff = windows::ctrl_logoff()?;
        tokio::spawn(async move {
            loop {
                let what = tokio::select! {
                    Some(()) = ctrl_c.recv() => "CTRL_C",
                    Some(()) = ctrl_break.recv() => "CTRL_BREAK",
                    Some(()) = ctrl_close.recv() => "CTRL_CLOSE",
                    Some(()) = ctrl_shutdown.recv() => "CTRL_SHUTDOWN",
                    Some(()) = ctrl_logoff.recv() => "CTRL_LOGOFF",
                    else => break,
                };
                shutdown.on_signal(what);
            }
        });
        Ok(())
    }
}

fn run_diagnose_command(opts: &DiagnoseOpts) -> anyhow::Result<()> {
    let DiagnoseSubcommand::Missing(opts) = &opts.subcommand;
    let persistence_location = opts
        .persistence_location
        .clone()
        .map(Ok)
        .unwrap_or_else(SessionPersistenceConfig::default_json_persistence_folder)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .build()?;
    let reports = runtime.block_on(librtbit::report_missing_files(&persistence_location))?;
    match opts.output {
        DiagnoseOutput::Json => println!("{}", serde_json::to_string_pretty(&reports)?),
        DiagnoseOutput::Table => print_missing_table(&reports),
    }
    Ok(())
}

fn print_missing_table(reports: &[librtbit::MissingTorrentReport]) {
    if reports.is_empty() {
        println!("No torrents have missing or wrong-sized payload files.");
        return;
    }
    for report in reports {
        println!(
            "torrent {} {} ({})\nsave_path: {}\ndiagnosis: {:?}",
            report.id,
            report.name,
            report.info_hash,
            report.save_path.display(),
            report.diagnosis
        );
        println!("status\tparent\texpected\tactual\tpath");
        for file in &report.files {
            let (status, actual) = match file.status {
                librtbit::MissingFileStatus::Exists => ("exists", file.expected_size.to_string()),
                librtbit::MissingFileStatus::WrongSize { actual_size } => {
                    ("wrong-size", actual_size.to_string())
                }
                librtbit::MissingFileStatus::Absent => ("absent", "-".into()),
            };
            println!(
                "{status}\t{}\t{}\t{actual}\t{}",
                if file.parent_dir_exists {
                    "exists"
                } else {
                    "absent"
                },
                file.expected_size,
                file.path.display()
            );
        }
        println!();
    }
}

async fn parse_trackers_file(filename: &str) -> anyhow::Result<HashSet<url::Url>> {
    let content = tokio::fs::read_to_string(filename)
        .await
        .with_context(|| format!("error opening {filename}"))?;
    let trackers = content
        .lines()
        .filter_map(|s| {
            let s = s.trim();
            if s.is_empty() {
                return None;
            }
            url::Url::parse(s).ok()
        })
        .collect::<HashSet<url::Url>>();
    info!(filename, count = trackers.len(), "parsed trackers");
    Ok(trackers)
}

async fn async_main(mut opts: Opts, cancel: CancellationToken) -> anyhow::Result<()> {
    let log_config = init_logging(InitLoggingOptions {
        default_rust_log_value: Some(match opts.log_level.unwrap_or(LogLevel::Info) {
            LogLevel::Trace => "trace",
            LogLevel::Debug => "debug",
            LogLevel::Info => "info",
            LogLevel::Warn => "warn",
            LogLevel::Error => "error",
        }),
        log_file: opts.log_file.as_deref(),
        log_file_rust_log: Some(&opts.log_file_rust_log),
        log_file_rotation: opts.log_file_rotation.into(),
        log_file_max_files: opts.log_file_max_files,
        log_format: opts.log_format.into(),
    })?;

    match librtbit::try_increase_nofile_limit() {
        Ok(limit) => info!(limit = limit, "increased open file limit"),
        Err(e) => warn!("failed increasing open file limit: {:#}", e),
    };

    let trackers = if let Some(f) = &opts.trackers_filename {
        parse_trackers_file(f)
            .await
            .inspect_err(|e| warn!("error reading trackers file: {e:#}"))
            .unwrap_or_default()
    } else {
        Default::default()
    };

    let listen_mode = match opts.peer_transport {
        Some(t) => Some(librtbit::PeerTransport::from(t).listener_mode()),
        None => match (!opts.disable_tcp_listen, opts.enable_utp_listen) {
            (true, false) => Some(ListenerMode::TcpOnly),
            (false, true) => Some(ListenerMode::UtpOnly),
            (true, true) => Some(ListenerMode::TcpAndUtp),
            (false, false) => None,
        },
    };
    let listen = listen_mode.map(|mode| ListenerOptions {
        mode,
        listen_addr: (opts.listen_ip, opts.listen_port.unwrap_or(0)).into(),
        enable_upnp_port_forwarding: !opts.disable_upnp_port_forward,
        announce_port: opts.announce_port,
        ipv4_only: opts.ipv4_only,
        ..Default::default()
    });

    let mut sopts = SessionOptions {
        disable_dht: opts.disable_dht,
        ignore_saved_network: opts.ignore_saved_network,
        disable_dht_persistence: opts.disable_dht_persistence,
        dht_bootstrap_addrs: opts
            .dht_bootstrap_addrs
            .as_ref()
            .map(|s| s.split(",").map(|v| v.to_string()).collect()),
        dht_config: (opts.dht_dump_interval.is_some() || opts.dht_persistence_filename.is_some())
            .then(|| dht::PersistentDhtConfig {
                dump_interval: opts.dht_dump_interval,
                config_filename: opts.dht_persistence_filename.clone(),
                ..Default::default()
            }),
        // This will be overridden by "server start" below if needed.
        persist_interval: None,
        persistence: None,
        peer_id: None,
        listen,
        connect: Some(ConnectionOptions {
            proxy_url: opts.socks_url.take(),
            enable_tcp: match opts.peer_transport {
                Some(t) => librtbit::PeerTransport::from(t).tcp_enabled(),
                None => !opts.disable_tcp_connect,
            },
            peer_opts: Some(PeerConnectionOptions {
                connect_timeout: Some(opts.peer_connect_timeout),
                read_write_timeout: Some(opts.peer_read_write_timeout),
                ..Default::default()
            }),
        }),
        bind_device_name: opts.bind_device_name.take(),
        default_storage_factory: Some({
            fn wrap<S: StorageFactory + Clone>(s: S) -> impl StorageFactory {
                #[cfg(feature = "debug_slow_disk")]
                {
                    use librtbit::storage::middleware::{
                        slow::SlowStorageFactory, timing::TimingStorageFactory,
                    };
                    TimingStorageFactory::new("hdd".to_owned(), SlowStorageFactory::new(s))
                }
                #[cfg(not(feature = "debug_slow_disk"))]
                s
            }

            if opts.storage_read_only {
                wrap(FilesystemStorageFactory::read_only()).boxed()
            } else if opts.experimental_mmap_storage {
                wrap(MmapFilesystemStorageFactory::default()).boxed()
            } else {
                wrap(FilesystemStorageFactory::default()).boxed()
            }
        }),
        concurrent_init_limit: Some(opts.concurrent_init_limit),
        recheck_read_mibps: opts.recheck_read_mibps,
        root_span: None,
        defer_restore: false,
        fastresume: false,
        fastresume_validation_denom: None,
        cancellation_token: Some(cancel.clone()),
        disable_upload: opts.disable_upload,
        ratelimits: LimitsConfig {
            upload_bps: opts.ratelimit_upload_bps,
            download_bps: opts.ratelimit_download_bps,
            peer_limit: None,
            concurrent_init_limit: None,
        },
        mixed_mode: opts.mixed_mode.map(Into::into).unwrap_or_default(),
        blocklist_url: opts.blocklist_url.take(),
        allowlist_url: opts.allowlist_url.take(),
        fetch_allowlist: std::mem::take(&mut opts.fetch_allowlist),
        disable_local_service_discovery: opts.disable_local_peer_discovery,
        disable_trackers: opts.disable_trackers,
        force_tracker_interval: opts.force_tracker_interval,
        trackers,
        peer_limit: opts.peer_limit,
        runtime_worker_threads: Some(opts.max_blocking_threads as usize),
        ipv4_only: opts.ipv4_only,
        completed_folder: None,
        encryption: opts.encryption.into(),
        anonymous_mode: opts.anonymous_mode,
    };

    // Refuses to start if credentials.json exists but is corrupt, rather than running unauthenticated.
    let credential_store = Arc::new(CredentialStore::load(credentials_dir())?);

    // Stored credentials are checked against their hash by the HTTP API, so they are not
    // copied into basic_auth. The env var is only used when nothing is stored.
    let basic_auth = if let Some(username) = credential_store.username() {
        info!(%username, "loaded credentials from credential store");
        None
    } else if let Ok(up) = std::env::var("RTBIT_HTTP_BASIC_AUTH_USERPASS") {
        let (u, p) = up
            .split_once(":")
            .context("basic auth credentials should be in format username:password")?;
        Some((u.to_owned(), p.to_owned()))
    } else {
        None
    };

    indexarr_url_from_opts(&opts)?;
    // Settings changed through the API are saved next to the credentials and win over these.
    let indexarr = IndexarrStore::load(
        credentials_dir(),
        IndexarrConfig {
            enabled: opts.indexarr_enabled,
            url: opts.indexarr_url.clone().filter(|s| !s.trim().is_empty()),
            api_key: opts.indexarr_api_key.clone().filter(|s| !s.is_empty()),
        },
    );

    // Sessions are saved next to the credentials, so logins survive a restart.
    let token_store = Some(std::sync::Arc::new(
        librtbit::http_api::auth::TokenStore::load(credentials_dir()),
    ));
    let api_keys = Some(std::sync::Arc::new(
        librtbit::http_api::auth::ApiKeyStore::load(credentials_dir())?,
    ));

    let mut http_api_opts = HttpApiOptions {
        read_only: true,
        basic_auth,
        allow_create: opts.http_api_allow_create,
        token_store,
        credential_store: Some(credential_store),
        api_keys,
        shutdown_token: Some(cancel.clone()),

        // We need to install prometheus recorder early before we registered any metrics.
        #[cfg(feature = "prometheus")]
        prometheus_handle: match metrics_exporter_prometheus::PrometheusBuilder::new()
            .install_recorder()
        {
            Ok(handle) => Some(handle),
            Err(e) => {
                warn!("error installing prometheus recorder: {e:#}");
                None
            }
        },

        indexarr,

        ..Default::default()
    };

    match &opts.subcommand {
        SubCommand::Server(server_opts) => match &server_opts.subcommand {
            ServerSubcommand::Start(start_opts) => {
                // If the listen port wasn't set, default to 4240
                if let Some(l) = sopts.listen.as_mut()
                    && l.listen_addr.port() == 0
                {
                    l.listen_addr.set_port(4240);
                }

                if !start_opts.disable_persistence {
                    if let Some(p) = start_opts.persistence_location.as_ref() {
                        if p.starts_with("postgres://") {
                            #[cfg(feature = "postgres")]
                            {
                                sopts.persistence = Some(SessionPersistenceConfig::Postgres {
                                    connection_string: p.clone(),
                                })
                            }
                            #[cfg(not(feature = "postgres"))]
                            {
                                anyhow::bail!("rtbit was compiled without postgres support")
                            }
                        } else {
                            sopts.persistence = Some(SessionPersistenceConfig::Json {
                                folder: Some(p.into()),
                            })
                        }
                    } else {
                        sopts.persistence = Some(SessionPersistenceConfig::Json { folder: None })
                    }
                }

                http_api_opts.read_only = false;
                sopts.defer_restore = true;
                sopts.fastresume = start_opts.fastresume;
                sopts.fastresume_validation_denom = start_opts.fastresume_validation_denom;
                sopts.completed_folder = start_opts.completed_folder.as_deref().map(PathBuf::from);

                // One server per run directory: the JSON persistence folder, or the
                // credentials directory when state lives elsewhere. Held until this scope
                // ends, which also removes daemon.json on a clean exit.
                let run_dir = match &sopts.persistence {
                    Some(SessionPersistenceConfig::Json { folder: Some(f) }) => f.clone(),
                    _ => credentials_dir(),
                };
                let mut run_dir_lock = daemon_state::RunDirLock::acquire(&run_dir)?;

                let startup = StartupInfo::new(&sopts, Some(start_opts.output_folder.clone()));
                let session =
                    Session::new_with_opts(PathBuf::from(&start_opts.output_folder), sopts)
                        .await
                        .context("error initializing rtbit session")?;
                spawn_stats_printer(session.clone());

                if let Some(ref oc) = opts.on_complete_config {
                    let mut hook = session.on_complete_hook();
                    if let Some(v) = oc.auto_extract {
                        hook.auto_extract = v;
                    }
                    if let Some(v) = oc.extract_to_subfolder {
                        hook.extract_to_subfolder = v;
                    }
                    if oc.command.is_some() {
                        hook.command = oc.command.clone();
                    }
                    if oc.webhook_url.is_some() {
                        hook.webhook_url = oc.webhook_url.clone();
                    }
                    if oc.program.is_some() {
                        hook.program = oc.program.clone();
                    }
                    if let Some(args) = &oc.args {
                        hook.args = args.clone();
                    }
                    if let Some(a) = &oc.on_added {
                        hook.on_added = a.clone();
                    }
                    if let Some(a) = &oc.on_removed {
                        hook.on_removed = a.clone();
                    }
                    session.set_on_complete_hook(hook);
                }

                // Saved watch folders start here; the startup flag is added to
                // the saved list (runtime CRUD: /session/watch_folders). Their
                // watchers wait for the restore themselves.
                session
                    .start_watch_folders(start_opts.watch_folder.as_deref().map(Path::new))
                    .await;

                let http_api_fut = start_http_api(
                    cancel,
                    session.clone(),
                    opts.http_api_listen_addr
                        .unwrap_or((Ipv4Addr::LOCALHOST, 3030).into()),
                    http_api_opts,
                    &opts,
                    log_config,
                    startup,
                )
                .await?;
                let (bound_addr, http_api_fut) = http_api_fut;
                run_dir_lock.write_state(bound_addr).with_context(|| {
                    format!(
                        "cannot write {} in {}",
                        daemon_state::STATE_FILE,
                        run_dir_lock.run_dir().display()
                    )
                })?;

                let result = http_api_fut.await;
                // The signal handler cancels the HTTP API, so this also runs on
                // SIGINT and SIGTERM. Save torrent state before the process exits,
                // but never let a slow persistence backend outlive the shutdown
                // deadline (the signal handler enforces the same hard bound).
                if tokio::time::timeout(opts.shutdown_timeout, session.stop())
                    .await
                    .is_err()
                {
                    warn!(
                        timeout = ?opts.shutdown_timeout,
                        "graceful shutdown timed out before all torrent state was saved"
                    );
                }
                result
            }
        },
        SubCommand::Download(download_opts) => {
            if download_opts.torrent_path.is_empty() {
                anyhow::bail!("you must provide at least one URL to download")
            }

            // "rtbit download" is ephemeral, so disable all persistence.
            sopts.disable_dht_persistence = true;
            sopts.persistence = None;

            let mut disable_http_api = download_opts.disable_http_api;

            if download_opts.list {
                sopts.listen = None;
                disable_http_api = true;
            }

            if let Some(listen) = sopts.listen.as_mut() {
                // We are creating an ephemeral download, no point in port forwarding.
                listen.enable_upnp_port_forwarding = false;
            }

            let torrent_opts = || AddTorrentOptions {
                only_files_regex: download_opts.only_files_matching_regex.clone(),
                overwrite: download_opts.overwrite,
                list_only: download_opts.list,
                force_tracker_interval: opts.force_tracker_interval,
                sub_folder: download_opts.sub_folder.clone(),
                initial_peers: download_opts.initial_peers.as_ref().map(|p| &p.0).cloned(),
                disable_trackers: opts.disable_trackers,
                ..Default::default()
            };
            let startup = StartupInfo::new(
                &sopts,
                Some(
                    download_opts
                        .output_folder
                        .clone()
                        .unwrap_or_else(|| ".".to_owned()),
                ),
            );
            let session = Session::new_with_opts(
                download_opts
                    .output_folder
                    .as_ref()
                    .map(PathBuf::from)
                    .unwrap_or_default(),
                sopts,
            )
            .await
            .context("error initializing rtbit session")?;

            librtbit_spawn(
                trace_span!("stats_printer"),
                "stats_printer",
                stats_printer(session.clone()),
            );

            if !disable_http_api {
                let http_api_fut = start_http_api(
                    cancel.clone(),
                    session.clone(),
                    opts.http_api_listen_addr
                        .unwrap_or((Ipv4Addr::LOCALHOST, 0).into()),
                    http_api_opts,
                    &opts,
                    log_config,
                    startup,
                )
                .await?
                .1;
                librtbit_spawn(debug_span!("http_api"), "http_api", http_api_fut);
            }

            let mut added = false;
            let mut handles = Vec::new();

            for path in &download_opts.torrent_path {
                let handle = match session
                    .add_torrent(AddTorrent::from_cli_argument(path)?, Some(torrent_opts()))
                    .await
                {
                    Ok(v) => match v {
                        AddTorrentResponse::AlreadyManaged(id, handle) => {
                            info!(
                                "torrent {:?} is already managed, id={}",
                                handle.info_hash(),
                                id,
                            );
                            continue;
                        }
                        AddTorrentResponse::ListOnly(ListOnlyResponse {
                            info_hash: _,
                            info,
                            only_files,
                            ..
                        }) => {
                            for (idx, fd) in info.iter_file_details().enumerate() {
                                let included = match &only_files {
                                    Some(files) => files.contains(&idx),
                                    None => true,
                                };
                                info!(
                                    "File {:?}, size {}{}",
                                    fd.filename,
                                    SF::new(fd.len),
                                    if included { "" } else { ", will skip" }
                                )
                            }
                            continue;
                        }
                        AddTorrentResponse::Added(_, handle) => {
                            added = true;
                            handle
                        }
                    },
                    Err(err) => {
                        error!("error adding {:?}: {:?}", &path, err);
                        continue;
                    }
                };

                handles.push(handle);
            }

            if download_opts.list {
                Ok(())
            } else if added {
                if download_opts.exit_on_finish {
                    let results =
                        futures::future::join_all(handles.iter().map(|h| h.wait_until_completed()));
                    let results = tokio::select! {
                        _ = cancel.cancelled() => {
                            bail!(librtbit_core::spawn_utils::Cancelled);
                        },
                        r = results => r
                    };
                    if results.iter().any(|r| r.is_err()) {
                        anyhow::bail!("some downloads failed")
                    }
                    info!("All downloads completed, exiting");
                    Ok(())
                } else {
                    // Sleep forever.
                    cancel.cancelled().await;
                    bail!(librtbit_core::spawn_utils::Cancelled);
                }
            } else {
                anyhow::bail!("no torrents were added")
            }
        }
        SubCommand::Share(share_opts) => {
            if share_opts.path.is_empty() {
                anyhow::bail!("you must provide a path to share")
            }

            let path = PathBuf::from(&share_opts.path);
            if !path.exists() {
                anyhow::bail!("{path:?} does not exist")
            }

            // "rtbit share" is ephemeral, so disable all persistence.
            sopts.disable_dht_persistence = true;
            sopts.persistence = None;

            if sopts.listen.is_none() {
                anyhow::bail!("you disabled all listeners, can't share");
            }

            let trackers = sopts
                .trackers
                .iter()
                .chain(share_opts.trackers.iter())
                .map(|t| t.to_string())
                .collect();

            let startup = StartupInfo::new(&sopts, None);
            let session = Session::new_with_opts(PathBuf::new(), sopts)
                .await
                .context("error initializing rtbit session")?;

            let http_api_fut = start_http_api(
                cancel,
                session.clone(),
                opts.http_api_listen_addr
                    .unwrap_or((Ipv6Addr::UNSPECIFIED, 0).into()),
                http_api_opts,
                &opts,
                log_config,
                startup,
            )
            .await?
            .1;

            let (create_result, _) = session
                .create_and_serve_torrent(
                    &path,
                    CreateTorrentOptions {
                        name: share_opts.name.as_deref(),
                        trackers,
                        ..Default::default()
                    },
                )
                .await
                .context("error creating and sharing torrent")?;

            spawn_stats_printer(session.clone());

            tracing::warn!(
                "WARNING: torrents are public, anyone can download it, even if they don't have the magnet link"
            );
            println!("share this magnet link: {}", create_result.as_magnet());

            http_api_fut.await
        }
        SubCommand::Completions(_) => unreachable!(),
        SubCommand::Auth(_) => unreachable!(),
        SubCommand::Config(_) => unreachable!(),
        SubCommand::Diagnose(_) => unreachable!(),
    }
}

/// What the startup banner reports besides the HTTP API address. Callers build it from the
/// session options before those are moved into the session.
struct StartupInfo {
    download_folder: Option<String>,
    state_location: String,
    bittorrent_listen: String,
}

impl StartupInfo {
    fn new(sopts: &SessionOptions, download_folder: Option<String>) -> Self {
        Self {
            download_folder,
            state_location: describe_state_location(sopts.persistence.as_ref()),
            bittorrent_listen: match sopts.listen.as_ref() {
                Some(listen) => listen.listen_addr.to_string(),
                None => "disabled".to_owned(),
            },
        }
    }
}

/// Describe where session state is kept, for the startup banner.
fn describe_state_location(persistence: Option<&SessionPersistenceConfig>) -> String {
    match persistence {
        None => "disabled (nothing is saved between runs)".to_owned(),
        Some(SessionPersistenceConfig::Json {
            folder: Some(folder),
        }) => folder.display().to_string(),
        Some(SessionPersistenceConfig::Json { folder: None }) => {
            SessionPersistenceConfig::default_json_persistence_folder()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| "default location".to_owned())
        }
        #[cfg(feature = "postgres")]
        Some(SessionPersistenceConfig::Postgres { .. }) => "postgres".to_owned(),
    }
}

/// Describe the HTTP API auth state for the startup banner.
fn describe_auth(basic_auth_user: Option<&str>, web_ui_url: &str) -> String {
    match basic_auth_user {
        Some(user) => format!("enabled (user {user:?})"),
        None => {
            format!("not set up; open {web_ui_url} to create credentials before exposing this port")
        }
    }
}

/// Resolve the authenticated username for the startup banner from static basic auth or the
/// persistent credential store.
fn banner_auth_user(
    basic_auth: Option<&(String, String)>,
    credential_store: Option<&CredentialStore>,
) -> Option<String> {
    basic_auth
        .map(|(user, _)| user.clone())
        .or_else(|| credential_store.and_then(|store| store.username()))
}

/// Return the URLs to display for the HTTP API / web UI.
///
/// When bound to an unspecified address (`0.0.0.0` or `[::]`), resolve the
/// interface addresses reported by the kernel via `list_interfaces()`.
/// Falls back to `http://{listen_addr}/` if no suitable addresses are found.
fn web_ui_urls_for_listen_addr(
    listen_addr: SocketAddr,
    interfaces: &[librtbit::InterfaceInfo],
) -> Vec<String> {
    if !listen_addr.ip().is_unspecified() {
        return vec![format!("http://{listen_addr}/")];
    }

    let port = listen_addr.port();
    let is_v6_bind = listen_addr.is_ipv6();
    let mut urls: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for iface in interfaces {
        for &ip in &iface.addresses {
            if ip.is_unspecified() || ip.is_multicast() {
                continue;
            }
            // Skip IPv6 addresses when bound only to IPv4 (0.0.0.0).
            if !is_v6_bind && ip.is_ipv6() {
                continue;
            }
            if seen.insert(ip) {
                urls.push(format!("http://{}/", SocketAddr::new(ip, port)));
            }
        }
    }

    if urls.is_empty() {
        vec![format!("http://{listen_addr}/")]
    } else {
        urls
    }
}

/// Log the startup banner: where the web UI is, whether auth is set up, and where state and
/// downloads live. Each line is a separate info event so it greps cleanly.
fn log_startup_banner(listen_addr: SocketAddr, basic_auth_user: Option<&str>, info: &StartupInfo) {
    let interfaces = if listen_addr.ip().is_unspecified() {
        librtbit::list_interfaces()
    } else {
        Vec::new()
    };
    let web_ui_urls = web_ui_urls_for_listen_addr(listen_addr, &interfaces);
    let first_url = &web_ui_urls[0];
    let downloads = info.download_folder.as_deref().unwrap_or("none");
    for url in &web_ui_urls {
        info!("{:>18}: {url}", "web UI and API");
    }
    let lines = [
        ("auth", describe_auth(basic_auth_user, first_url)),
        ("state", info.state_location.clone()),
        ("downloads", downloads.to_owned()),
        ("bittorrent listen", info.bittorrent_listen.clone()),
    ];
    for (label, value) in lines {
        info!("{label:>18}: {value}");
    }
}

/// Runs `rtbit config ...`.
fn run_config_command(opts: &Opts, config_opts: &ConfigOpts) -> anyhow::Result<()> {
    match config_opts.subcommand {
        ConfigSubcommand::Dump => {
            print!("{}", toml::to_string_pretty(&config_file::dump(opts))?);
        }
    }
    Ok(())
}

/// Directory holding `credentials.json`. It uses data_dir (not config_dir) so it lands
/// inside XDG_DATA_HOME, which is always writable in the Docker image.
/// `RTBIT_CREDENTIALS_DIR` overrides it, so a test or a self-check can run a server without
/// touching the user's real credentials.
fn credentials_dir() -> PathBuf {
    credentials_dir_from(std::env::var_os(CREDENTIALS_DIR_ENV))
}

/// Overrides [`credentials_dir`] when set and non-empty.
const CREDENTIALS_DIR_ENV: &str = "RTBIT_CREDENTIALS_DIR";

fn credentials_dir_from(overridden: Option<std::ffi::OsString>) -> PathBuf {
    if let Some(dir) = overridden.filter(|dir| !dir.is_empty()) {
        return PathBuf::from(dir);
    }
    librtbit_core::directories::get_configuration_directory("session")
        .map(|d| d.data_dir().to_owned())
        .unwrap_or_else(|_| PathBuf::from("."))
}

/// Where `rss.db` lives; see [`choose_rss_dir`]. Never fails.
fn rss_dir(opts: &Opts) -> PathBuf {
    let new = if let SubCommand::Server(ServerOpts {
        subcommand: ServerSubcommand::Start(start),
        ..
    }) = &opts.subcommand
        && let Some(p) = start.persistence_location.as_deref()
        && !start.disable_persistence
        && !p.starts_with("postgres://")
    {
        Some(PathBuf::from(p))
    } else {
        None
    };
    let legacy = SessionPersistenceConfig::default_json_persistence_folder().ok();
    let dir = choose_rss_dir(legacy, new, Path::new("."));
    info!("RSS database directory: {}", dir.display());
    dir
}

/// In order: the `--persistence-location` folder once an `rss.db` exists there (a moved
/// install keeps using it); an existing `rss.db` in the legacy location (the platform data
/// directory), so upgrades don't lose feeds and rules; when the platform lookup failed, an
/// existing `rss.db` in `cwd` (where such installs always kept it); then, for a fresh install,
/// the persistence location, the legacy location, `cwd`.
fn choose_rss_dir(
    legacy: Option<PathBuf>,
    persistence_location: Option<PathBuf>,
    cwd: &Path,
) -> PathBuf {
    let has_db = |dir: &Path| dir.join("rss.db").exists();
    if let Some(new) = &persistence_location
        && has_db(new)
    {
        return new.clone();
    }
    match &legacy {
        Some(l) if has_db(l) => return l.clone(),
        None if has_db(cwd) => return cwd.to_owned(),
        _ => {}
    }
    persistence_location
        .or(legacy)
        .unwrap_or_else(|| cwd.to_owned())
}

/// Runs `rtbit auth ...`. The new password is read from stdin so it never appears in argv.
fn run_auth_command(opts: &AuthOpts) -> anyhow::Result<()> {
    match &opts.subcommand {
        AuthSubcommand::ResetPassword(reset) => {
            anyhow::ensure!(!reset.username.is_empty(), "username must not be empty");
            let password = read_password_from_stdin()?;

            let dir = credentials_dir();
            CredentialStore::reset_credentials(dir.clone(), &reset.username, &password)
                .with_context(|| format!("cannot write credentials to {}", dir.display()))?;
            println!(
                "stored new credentials for {} in {}",
                reset.username,
                dir.join("credentials.json").display()
            );
            println!("restart rtbit so a running server picks them up");
        }
        AuthSubcommand::Provision(account) => {
            anyhow::ensure!(!account.username.is_empty(), "username must not be empty");
            let password = read_password_from_stdin()?;

            let dir = credentials_dir();
            let created = CredentialStore::provision(dir.clone(), &account.username, &password)
                .with_context(|| format!("cannot write credentials to {}", dir.display()))?;
            if created {
                println!("provisioned admin user {}", account.username);
            } else {
                eprintln!(
                    "credentials already exist in {}; nothing changed",
                    dir.join("credentials.json").display()
                );
                std::process::exit(EXIT_ALREADY_PROVISIONED);
            }
        }
        AuthSubcommand::SetReadOnlyUser(account) => {
            anyhow::ensure!(!account.username.is_empty(), "username must not be empty");
            let password = read_password_from_stdin()?;

            let dir = credentials_dir();
            let store = CredentialStore::open(dir.clone())
                .with_context(|| format!("cannot read credentials in {}", dir.display()))?;
            store.set_read_only_user(&account.username, &password)?;
            println!("stored read-only user {}", account.username);
            println!("restart rtbit so a running server picks it up");
        }
        AuthSubcommand::RemoveReadOnlyUser => {
            let dir = credentials_dir();
            let store = CredentialStore::open(dir.clone())
                .with_context(|| format!("cannot read credentials in {}", dir.display()))?;
            if store.remove_read_only_user()? {
                println!("removed the read-only user");
                println!("restart rtbit so a running server picks it up");
            } else {
                println!("there is no read-only user to remove");
            }
        }
    }
    Ok(())
}

/// Exit code of `rtbit auth provision` when credentials already exist.
const EXIT_ALREADY_PROVISIONED: i32 = 4;

/// Reads one line from stdin, so a password never appears in argv.
fn read_password_from_stdin() -> anyhow::Result<String> {
    let mut line = String::new();
    io::stdin()
        .read_line(&mut line)
        .context("cannot read the password from stdin")?;
    let password = line.trim_end_matches(['\r', '\n']).to_owned();
    anyhow::ensure!(!password.is_empty(), "the password must not be empty");
    Ok(password)
}

async fn start_http_api(
    cancel: CancellationToken,
    session: Arc<Session>,
    listen_addr: SocketAddr,
    mut http_api_opts: HttpApiOptions,
    opts: &Opts,
    log_config: InitLoggingResult,
    startup: StartupInfo,
) -> anyhow::Result<(
    SocketAddr,
    impl Future<Output = anyhow::Result<()>> + use<> + 'static,
)> {
    let api = Api::new(
        session.clone(),
        Some(log_config.log_filter),
        Some(log_config.line_broadcast),
    );

    // Initialize RSS database and monitor
    {
        let rss_dir = rss_dir(opts);
        let rss_db_path = rss_dir.join("rss.db");
        match librtbit::rss::db::RssDatabase::open(&rss_db_path) {
            Ok(db) => {
                let db = Arc::new(parking_lot::Mutex::new(db));
                info!("RSS database opened at {}", rss_db_path.display());

                let monitor =
                    librtbit::rss::monitor::RssMonitor::new(db.clone(), api.clone(), Some(500));
                // Feed items are recorded as seen before they are added, and adds
                // fail while the saved torrents are restoring: wait, or a match
                // would be dropped for good.
                let rss_notify = monitor.notify_handle();
                let restoring = api.session().clone();
                tokio::spawn(async move {
                    if restoring.wait_restored().await {
                        monitor.run().await
                    }
                });
                info!("RSS monitor started");

                http_api_opts.rss_db = Some(db);
                http_api_opts.rss_notify = Some(rss_notify);
                http_api_opts.rss_history_limit = Some(500);
            }
            Err(e) => {
                warn!("Failed to open RSS database: {:#}", e);
            }
        }
    }

    // Native autobrr: IRC announce listener, filters and auto-add. It shares
    // the RSS data directory.
    {
        let path = rss_dir(opts).join("autobrr.db");
        match librtbit::autobrr::db::AutobrrDatabase::open(&path) {
            Ok(db) => {
                let svc = librtbit::autobrr::service::AutobrrService::new(
                    Arc::new(parking_lot::Mutex::new(db)),
                    Arc::new(librtbit::autobrr::service::SessionSink::new(api.clone())),
                );
                // An IRC announce can't be replayed and adds fail while the
                // saved torrents are restoring, so start listening afterwards.
                let started = svc.clone();
                let restoring = api.session().clone();
                tokio::spawn(async move {
                    if restoring.wait_restored().await {
                        started.start();
                    }
                });
                info!("autobrr started ({})", path.display());
                http_api_opts.autobrr = Some(svc);
            }
            Err(e) => warn!("Failed to open autobrr database: {:#}", e),
        }
    }

    #[cfg(target_os = "linux")]
    let systemd_listener = api_socket_from_systemd().unwrap_or_else(|e| {
        error!("systemd socket-activation failed: {e}");
        None
    });
    #[cfg(not(target_os = "linux"))]
    let systemd_listener = None;
    let listener = match systemd_listener {
        Some(listener) => listener,
        None => TcpListener::bind_tcp(listen_addr, Default::default())
            .with_context(|| format!("error binding HTTP server to {listen_addr}"))?,
    };

    let listen_addr = listener.bind_addr();
    http_api_opts.web_ui_port = Some(listen_addr.port());
    let basic_auth_user = banner_auth_user(
        http_api_opts.basic_auth.as_ref(),
        http_api_opts.credential_store.as_deref(),
    );
    log_startup_banner(listen_addr, basic_auth_user.as_deref(), &startup);
    let http_api = HttpApi::new(api, Some(http_api_opts));

    // Always set up, so it can be switched on later through the API.
    let upnp_router = session
        .init_upnp_server(librtbit::upnp_media_server::UpnpMediaServerOptions {
            http_listen_addr: listen_addr,
            enabled: opts.enable_upnp_server,
            friendly_name: opts.upnp_server_friendly_name.clone(),
            default_friendly_name: format!(
                "rtbit@{}",
                gethostname::gethostname().to_string_lossy()
            ),
        })
        .await
        .context("error starting UPNP server")?;
    let http_api_fut = http_api.make_http_api_and_run(listener, Some(upnp_router));

    Ok((listen_addr, async move {
        let res = tokio::select! {
            _ = cancel.cancelled() => {
                session.stop_upnp_server().await;
                bail!(librtbit_core::spawn_utils::Cancelled)
            }
            r = http_api_fut => r,
        };
        res.context("error running server")
    }))
}

async fn stats_printer(session: Arc<Session>) -> Result<(), &'static str> {
    // Per-torrent progress is logged at DEBUG every second; only state changes are logged at INFO.
    let last_phase = std::cell::RefCell::new(std::collections::HashMap::new());
    loop {
        session.with_torrents(|torrents| {
                let mut last_phase = last_phase.borrow_mut();
                // Rebuilt each tick so removed torrents drop out of the map.
                let mut prev_phase = std::mem::take(&mut *last_phase);
                for (idx, torrent) in torrents {
                    let stats = torrent.stats();
                    let phase = if matches!(stats.state, TorrentStatsState::Initializing) {
                        "initializing"
                    } else if stats.finished {
                        "finished"
                    } else {
                        "active"
                    };
                    last_phase.insert(idx, phase);
                    if prev_phase.remove(&idx) != Some(phase) {
                        info!("[{}] {}", idx, phase);
                    }
                    if let TorrentStatsState::Initializing = stats.state {
                        let total = stats.total_bytes;
                        let progress = stats.progress_bytes;
                        let pct =  (progress as f64 / total as f64) * 100f64;
                        debug!("[{}] initializing {:.2}%", idx, pct);
                        continue;
                    }
                    let (live, live_stats) = match (torrent.live(), stats.live.as_ref()) {
                        (Some(live), Some(live_stats)) => (live, live_stats),
                        _ => continue
                    };
                    let down_speed = live.down_speed_estimator();
                    let up_speed = live.up_speed_estimator();
                    let total = stats.total_bytes;
                    let progress = stats.progress_bytes;
                    let downloaded_pct = if stats.finished {
                        100f64
                    } else {
                        (progress as f64 / total as f64) * 100f64
                    };
                    let time_remaining = down_speed.time_remaining();
                    let eta = match &time_remaining {
                        Some(d) => format!(", ETA: {d:?}"),
                        None => String::new()
                    };
                    let peer_stats = &live_stats.snapshot.peer_stats;
                    debug!(
                        "[{}]: {:.2}% ({:.2} / {:.2}), ↓{:.2} MiB/s, ↑{:.2} MiB/s ({:.2}){}, {{live: {}, queued: {}, dead: {}, known: {}}}",
                        idx,
                        downloaded_pct,
                        SF::new(progress),
                        SF::new(total),
                        down_speed.mbps(),
                        up_speed.mbps(),
                        SF::new(live_stats.snapshot.uploaded_bytes),
                        eta,
                        peer_stats.live,
                        peer_stats.queued + peer_stats.connecting,
                        peer_stats.dead,
                        peer_stats.seen,
                    );
                }
            });
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

fn spawn_stats_printer(session: Arc<Session>) {
    librtbit_spawn(
        trace_span!("stats_printer"),
        "stats_printer",
        stats_printer(session.clone()),
    );
}

#[cfg(test)]
mod tests {
    /// An empty directory, and one holding an `rss.db`.
    fn dirs() -> (tempfile::TempDir, tempfile::TempDir) {
        let with_db = tempfile::tempdir().unwrap();
        std::fs::write(with_db.path().join("rss.db"), b"").unwrap();
        (tempfile::tempdir().unwrap(), with_db)
    }

    #[test]
    fn rss_dir_keeps_existing_legacy_db() {
        let (empty, legacy) = dirs();
        let got = super::choose_rss_dir(
            Some(legacy.path().to_owned()),
            Some(empty.path().to_owned()),
            empty.path(),
        );
        assert_eq!(got, legacy.path());
    }

    #[test]
    fn rss_dir_fresh_install_uses_persistence_location() {
        let (cwd, _) = dirs();
        let legacy = tempfile::tempdir().unwrap();
        let got = super::choose_rss_dir(
            Some(legacy.path().to_owned()),
            Some("/new".into()),
            cwd.path(),
        );
        assert_eq!(got, PathBuf::from("/new"));
    }

    #[test]
    fn rss_dir_lookup_failure_falls_back() {
        let (cwd, _) = dirs();
        assert_eq!(
            super::choose_rss_dir(None, Some("/new".into()), cwd.path()),
            PathBuf::from("/new")
        );
        assert_eq!(super::choose_rss_dir(None, None, cwd.path()), cwd.path());
    }

    /// WI-5443 3a: the platform lookup failed, so earlier runs kept `rss.db` in the current
    /// directory; it stays there even when a persistence location is given now.
    #[test]
    fn rss_dir_lookup_failure_keeps_an_existing_db_in_cwd() {
        let (new, cwd) = dirs();
        let got = super::choose_rss_dir(None, Some(new.path().to_owned()), cwd.path());
        assert_eq!(got, cwd.path());
    }

    /// WI-5443 3b: once the persistence location holds an `rss.db`, it wins over a leftover
    /// legacy one.
    #[test]
    fn rss_dir_prefers_the_new_location_once_it_has_a_db() {
        let (empty, legacy) = dirs();
        let (_, new) = dirs();
        let got = super::choose_rss_dir(
            Some(legacy.path().to_owned()),
            Some(new.path().to_owned()),
            empty.path(),
        );
        assert_eq!(got, new.path());
    }

    use crate::{LogFormatArg, LogRotationArg, Opts, credentials_dir_from};
    use clap::Parser;
    use std::path::PathBuf;

    #[test]
    fn announce_port_is_initialized_from_cli_value() {
        let opts = Opts::try_parse_from([
            "rtbit",
            "--announce-port",
            "51234",
            "server",
            "start",
            "/tmp/rtbit-startup-test",
        ])
        .unwrap();

        assert_eq!(opts.announce_port, Some(51_234));
    }

    #[test]
    fn read_only_storage_is_initialized_from_cli_flag() {
        let opts = Opts::try_parse_from([
            "rtbit",
            "--storage-read-only",
            "server",
            "start",
            "/tmp/rtbit-startup-test",
        ])
        .unwrap();

        assert!(opts.storage_read_only);
    }

    #[test]
    fn read_only_storage_rejects_mmap_storage() {
        let result = Opts::try_parse_from([
            "rtbit",
            "--storage-read-only",
            "--experimental-mmap-storage",
            "server",
            "start",
            "/tmp/rtbit-startup-test",
        ]);

        assert!(result.is_err());
    }

    fn parse_server_opts(extra: &[&str]) -> Opts {
        let mut args = vec!["rtbit"];
        args.extend_from_slice(extra);
        args.extend_from_slice(&["server", "start", "/tmp/rtbit-startup-test"]);
        Opts::try_parse_from(args).unwrap()
    }

    #[test]
    fn credentials_dir_honours_a_non_empty_override() {
        assert_eq!(
            credentials_dir_from(Some("/x/creds".into())),
            PathBuf::from("/x/creds")
        );
        assert_eq!(
            credentials_dir_from(Some("".into())),
            credentials_dir_from(None)
        );
    }

    #[test]
    fn log_file_defaults_to_info_not_librtbit_debug() {
        let opts = parse_server_opts(&[]);
        assert_eq!(opts.log_file_rust_log, "info");
    }

    #[test]
    fn log_format_and_rotation_default_to_text_and_never() {
        let opts = parse_server_opts(&[]);
        assert!(matches!(opts.log_format, LogFormatArg::Text));
        assert!(matches!(opts.log_file_rotation, LogRotationArg::Never));
        assert_eq!(opts.log_file_max_files, None);
    }

    #[test]
    fn log_format_and_rotation_are_configurable() {
        let opts = parse_server_opts(&[
            "--log-format",
            "json",
            "--log-file",
            "/tmp/rtbit.log",
            "--log-file-rotation",
            "daily",
            "--log-file-max-files",
            "7",
        ]);
        assert!(matches!(opts.log_format, LogFormatArg::Json));
        assert!(matches!(opts.log_file_rotation, LogRotationArg::Daily));
        assert_eq!(opts.log_file_max_files, Some(7));
    }

    #[test]
    fn shutdown_timeout_defaults_to_30s_and_is_configurable() {
        let opts = parse_server_opts(&[]);
        assert_eq!(opts.shutdown_timeout, std::time::Duration::from_secs(20));

        let opts = parse_server_opts(&["--shutdown-timeout", "2m"]);
        assert_eq!(opts.shutdown_timeout, std::time::Duration::from_secs(120));
    }

    #[test]
    fn indexarr_is_disabled_by_default() {
        let opts = parse_server_opts(&[]);
        assert!(!opts.indexarr_enabled);
        assert_eq!(crate::indexarr_url_from_opts(&opts).unwrap(), None);
    }

    #[test]
    fn indexarr_flags_are_parsed_by_clap() {
        let opts = parse_server_opts(&[
            "--indexarr-enabled",
            "--indexarr-url",
            "http://indexarr:8080",
            "--indexarr-api-key",
            "secret",
        ]);
        assert!(opts.indexarr_enabled);
        assert_eq!(
            crate::indexarr_url_from_opts(&opts).unwrap().as_deref(),
            Some("http://indexarr:8080")
        );
        assert_eq!(opts.indexarr_api_key.as_deref(), Some("secret"));
    }

    #[test]
    fn indexarr_enabled_without_url_is_an_error() {
        let opts = parse_server_opts(&["--indexarr-enabled"]);
        let err = crate::indexarr_url_from_opts(&opts).unwrap_err();
        assert!(format!("{err:#}").contains("no URL is set"), "{err:#}");
    }

    #[test]
    fn indexarr_rejects_malformed_or_non_http_url() {
        for bad in ["not a url", "ftp://indexarr:8080"] {
            let opts = parse_server_opts(&["--indexarr-enabled", "--indexarr-url", bad]);
            let err = crate::indexarr_url_from_opts(&opts).unwrap_err();
            assert!(
                format!("{err:#}").contains("Indexarr URL"),
                "{bad}: {err:#}"
            );
        }
    }

    #[test]
    fn indexarr_url_without_enabled_is_ignored() {
        let opts = parse_server_opts(&["--indexarr-url", "http://indexarr:8080"]);
        assert_eq!(crate::indexarr_url_from_opts(&opts).unwrap(), None);
    }

    #[test]
    fn web_ui_urls_expands_unspecified_listen_addr_from_interfaces() {
        use librtbit::InterfaceInfo;
        use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

        let interfaces = vec![
            InterfaceInfo {
                name: "eth0".to_owned(),
                addresses: vec![
                    IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)),
                    IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1)),
                ],
            },
            InterfaceInfo {
                name: "lo".to_owned(),
                addresses: vec![
                    IpAddr::V4(Ipv4Addr::LOCALHOST),
                    IpAddr::V6(Ipv6Addr::LOCALHOST),
                    IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                    // Duplicate should be ignored
                    IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)),
                ],
            },
        ];

        let v6_any = SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 3030);
        assert_eq!(
            crate::web_ui_urls_for_listen_addr(v6_any, &interfaces),
            vec![
                "http://192.168.1.10:3030/",
                "http://[fe80::1]:3030/",
                "http://127.0.0.1:3030/",
                "http://[::1]:3030/",
            ]
        );

        let v4_any = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 3030);
        assert_eq!(
            crate::web_ui_urls_for_listen_addr(v4_any, &interfaces),
            vec!["http://192.168.1.10:3030/", "http://127.0.0.1:3030/"]
        );

        // Falls back to listen_addr when no interface addresses are present
        assert_eq!(
            crate::web_ui_urls_for_listen_addr(v6_any, &[]),
            vec!["http://[::]:3030/"]
        );

        // Specific listen_addr is returned verbatim
        let specific = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)), 3030);
        assert_eq!(
            crate::web_ui_urls_for_listen_addr(specific, &interfaces),
            vec!["http://10.0.0.5:3030/"]
        );
    }

    #[test]
    fn auth_banner_says_setup_required_until_credentials_exist() {
        let url = "http://127.0.0.1:3030/";
        assert_eq!(
            crate::describe_auth(Some("admin"), url),
            "enabled (user \"admin\")"
        );
        let unset = crate::describe_auth(None, url);
        assert!(unset.starts_with("not set up"), "{unset}");
        assert!(unset.contains(url), "{unset}");
    }

    #[test]
    fn banner_auth_user_uses_credential_store_when_basic_auth_is_unset() {
        let dir = tempfile::tempdir().unwrap();
        let store =
            librtbit::http_api::auth::CredentialStore::load(dir.path().to_path_buf()).unwrap();
        assert_eq!(crate::banner_auth_user(None, Some(&store)), None);

        store.set_credentials("alice", "s3cr3t-password").unwrap();
        assert_eq!(
            crate::banner_auth_user(None, Some(&store)).as_deref(),
            Some("alice")
        );

        let basic = ("bob".to_owned(), "pw".to_owned());
        assert_eq!(
            crate::banner_auth_user(Some(&basic), Some(&store)).as_deref(),
            Some("bob")
        );
        assert_eq!(crate::banner_auth_user(None, None), None);
    }

    #[test]
    fn state_location_banner_describes_json_folder_and_disabled_persistence() {
        use librtbit::SessionPersistenceConfig;
        assert!(crate::describe_state_location(None).starts_with("disabled"));
        let folder = SessionPersistenceConfig::Json {
            folder: Some("/var/lib/rtbit".into()),
        };
        assert_eq!(
            crate::describe_state_location(Some(&folder)),
            "/var/lib/rtbit"
        );
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn umask_error_echoes_the_rejected_value() {
        let err = crate::parse_umask("089").unwrap_err();
        assert!(format!("{err:#}").contains("\"089\""), "{err:#}");
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn test_parse_umask() {
        use crate::parse_umask;
        let range = b'0'..=b'7';
        for d0 in range.clone() {
            for d1 in range.clone() {
                for d2 in range.clone() {
                    let inp = [d0, d1, d2];
                    let inp_str = std::str::from_utf8(&inp).unwrap();
                    let parsed = parse_umask(inp_str).expect(inp_str);
                    let expected = format!("{parsed:03o}");
                    assert_eq!(inp_str, expected);
                }
            }
        }
    }
}
