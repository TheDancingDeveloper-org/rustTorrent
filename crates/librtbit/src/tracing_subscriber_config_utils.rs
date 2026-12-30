use std::{collections::VecDeque, io::LineWriter, path::Path, sync::Arc};

use anyhow::Context;
use bytes::Bytes;
use parking_lot::Mutex;
use tracing_subscriber::{
    EnvFilter, Layer, Registry,
    filter::{FilterExt, LevelFilter},
    fmt,
    fmt::MakeWriter,
    prelude::*,
    registry::LookupSpan,
    reload,
};

use crate::api::LogFilterHandle;

pub(crate) struct Subscriber {
    broadcast: LineBroadcast,
}

pub(crate) struct Writer {
    broadcast: LineBroadcast,
}

const LINE_BROADCAST_CAPACITY: usize = 1000;

#[derive(Clone)]
pub struct LineBroadcast {
    tx: tokio::sync::broadcast::Sender<Bytes>,
    history: Arc<Mutex<VecDeque<Bytes>>>,
}

impl LineBroadcast {
    pub fn receiver_count(&self) -> usize {
        self.tx.receiver_count()
    }

    pub fn subscribe(&self) -> (VecDeque<Bytes>, tokio::sync::broadcast::Receiver<Bytes>) {
        let history = self.history.lock();
        let receiver = self.tx.subscribe();
        (history.clone(), receiver)
    }

    fn send(&self, line: Bytes) {
        let mut history = self.history.lock();
        if history.len() == LINE_BROADCAST_CAPACITY {
            history.pop_front();
        }
        history.push_back(line.clone());
        let _ = self.tx.send(line);
    }
}

impl Subscriber {
    pub(crate) fn new() -> (Self, LineBroadcast) {
        let (tx, _) = tokio::sync::broadcast::channel(LINE_BROADCAST_CAPACITY);
        let broadcast = LineBroadcast {
            tx,
            history: Arc::new(Mutex::new(VecDeque::with_capacity(LINE_BROADCAST_CAPACITY))),
        };
        (
            Self {
                broadcast: broadcast.clone(),
            },
            broadcast,
        )
    }
}

impl MakeWriter<'_> for Subscriber {
    type Writer = LineWriter<Writer>;

    fn make_writer(&self) -> Self::Writer {
        LineWriter::new(Writer {
            broadcast: self.broadcast.clone(),
        })
    }
}

impl std::io::Write for Writer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let len = buf.len();
        self.broadcast.send(Bytes::copy_from_slice(buf));
        Ok(len)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Feeds the in-memory [`crate::log_ring`] so recent history can be served
/// over the HTTP API.
struct RingLayer;

#[derive(Default)]
struct RingVisitor {
    message: String,
    fields: String,
}

impl tracing::field::Visit for RingVisitor {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        use std::fmt::Write;
        if field.name() == "message" {
            let _ = write!(self.message, "{value:?}");
        } else {
            let _ = write!(self.fields, " {}={value:?}", field.name());
        }
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "message" {
            self.message.push_str(value);
        } else {
            self.record_debug(field, &value);
        }
    }
}

impl<S: tracing::Subscriber> Layer<S> for RingLayer {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let mut visitor = RingVisitor::default();
        event.record(&mut visitor);
        visitor.message.push_str(&visitor.fields);
        crate::log_ring::global().push((*event.metadata().level()).into(), visitor.message);
    }
}

/// Collects a span's or event's fields as JSON values.
#[derive(Default)]
struct JsonVisitor(serde_json::Map<String, serde_json::Value>);

impl tracing::field::Visit for JsonVisitor {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0
            .insert(field.name().to_owned(), format!("{value:?}").into());
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.0.insert(field.name().to_owned(), value.into());
    }

    fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
        self.0.insert(field.name().to_owned(), value.into());
    }

    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        self.0.insert(field.name().to_owned(), value.into());
    }

    fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
        self.0.insert(field.name().to_owned(), value.into());
    }

    fn record_f64(&mut self, field: &tracing::field::Field, value: f64) {
        self.0.insert(field.name().to_owned(), value.into());
    }
}

/// A span's recorded fields, kept for the per-torrent log entries.
struct SpanJsonFields(serde_json::Map<String, serde_json::Value>);

/// Marks the `torrent{id}` span that the session opens for each torrent.
struct TorrentSpan(crate::session::TorrentId);

/// The session's per-torrent span: `debug_span!("torrent", id)`.
const TORRENT_SPAN_NAME: &str = "torrent";

/// Feeds [`crate::log_ring::torrent_logs`]: every event inside a torrent's
/// `torrent{id}` span is kept in that torrent's ring.
struct TorrentLogLayer;

impl<S> Layer<S> for TorrentLogLayer
where
    S: tracing::Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        id: &tracing::span::Id,
        ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let Some(span) = ctx.span(id) else { return };
        let mut fields = JsonVisitor::default();
        attrs.record(&mut fields);
        let mut extensions = span.extensions_mut();
        if attrs.metadata().name() == TORRENT_SPAN_NAME
            && let Some(torrent) = fields.0.get("id").and_then(|v| v.as_u64())
            && let Ok(torrent) = usize::try_from(torrent)
        {
            // A new torrent under a reused id starts with an empty history.
            crate::log_ring::torrent_logs().remove(torrent);
            extensions.insert(TorrentSpan(torrent));
        }
        extensions.insert(SpanJsonFields(fields.0));
    }

    fn on_record(
        &self,
        id: &tracing::span::Id,
        values: &tracing::span::Record<'_>,
        ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let Some(span) = ctx.span(id) else { return };
        let mut extensions = span.extensions_mut();
        if let Some(fields) = extensions.get_mut::<SpanJsonFields>() {
            let mut visitor = JsonVisitor(std::mem::take(&mut fields.0));
            values.record(&mut visitor);
            fields.0 = visitor.0;
        }
    }

    fn on_event(&self, event: &tracing::Event<'_>, ctx: tracing_subscriber::layer::Context<'_, S>) {
        let Some(scope) = ctx.event_scope(event) else {
            return;
        };
        let mut torrent = None;
        let mut spans = Vec::new();
        for span in scope.from_root() {
            let extensions = span.extensions();
            if let Some(TorrentSpan(id)) = extensions.get::<TorrentSpan>() {
                torrent = Some(*id);
            }
            let mut fields = extensions
                .get::<SpanJsonFields>()
                .map(|f| f.0.clone())
                .unwrap_or_default();
            fields.insert("name".to_owned(), span.name().into());
            spans.push(fields);
        }
        let Some(torrent) = torrent else { return };

        let mut fields = JsonVisitor::default();
        event.record(&mut fields);
        let metadata = event.metadata();
        let mut timestamp = String::new();
        let _ = fmt::time::FormatTime::format_time(
            &fmt::time::SystemTime,
            &mut fmt::format::Writer::new(&mut timestamp),
        );
        crate::log_ring::torrent_logs().push(torrent, |id| crate::log_ring::TorrentLogEntry {
            id,
            timestamp,
            level: metadata.level().as_str().to_owned(),
            target: metadata.target().to_owned(),
            fields: fields.0,
            spans,
        });
    }

    fn on_close(&self, id: tracing::span::Id, ctx: tracing_subscriber::layer::Context<'_, S>) {
        // The torrent span closes when the torrent is dropped from the session.
        if let Some(span) = ctx.span(&id)
            && let Some(TorrentSpan(torrent)) = span.extensions().get::<TorrentSpan>()
        {
            crate::log_ring::torrent_logs().remove(*torrent);
        }
    }
}

/// What the WebUI log views capture regardless of the console filter, so the
/// server and per-torrent logs are never empty at the default `info`.
const CAPTURE_FLOOR: &str = "info,librtbit=debug";

/// The filter of a layer that feeds a WebUI log view: the capture floor, or
/// anything the configured (and runtime-changeable) filter enables, plus
/// every rtbit span, so an event always carries its `torrent{id}` context
/// whatever level the span was opened at.
fn capture_filter(
    configured: &str,
) -> anyhow::Result<(
    impl tracing_subscriber::layer::Filter<Registry> + Send + Sync + 'static,
    reload::Handle<EnvFilter, Registry>,
)> {
    let (configured, handle) = reload::Layer::new(
        EnvFilter::builder()
            .parse(configured)
            .with_context(|| format!("invalid log filter {configured:?}"))?,
    );
    let spans = tracing_subscriber::filter::filter_fn(|metadata| {
        metadata.is_span() && metadata.target().starts_with("librtbit")
    })
    .with_max_level_hint(LevelFilter::DEBUG);
    let floor = EnvFilter::builder()
        .parse(format!("{CAPTURE_FLOOR},{UTP_RCVBUF_QUIET}"))
        .context("invalid capture floor")?;
    Ok((spans.or(floor).or(configured), handle))
}

/// The layers behind the WebUI log views: the `/stream_logs` JSON broadcast
/// (whose history is kept whether or not a client is connected) and the
/// per-torrent rings. Both follow `configured`, changed later through the
/// returned reload handles.
#[allow(clippy::type_complexity)]
pub(crate) fn webui_log_layers(
    configured: &str,
    line_sub: Subscriber,
) -> anyhow::Result<(
    Vec<Box<dyn Layer<Registry> + Send + Sync>>,
    Vec<reload::Handle<EnvFilter, Registry>>,
)> {
    let (broadcast_filter, broadcast_handle) = capture_filter(configured)?;
    let (torrent_filter, torrent_handle) = capture_filter(configured)?;
    let broadcast = fmt::layer()
        .with_ansi(false)
        .fmt_fields(tracing_subscriber::fmt::format::JsonFields::new())
        .event_format(fmt::format().with_ansi(false).json())
        .with_writer(line_sub)
        .with_filter(broadcast_filter)
        .boxed();
    let torrents = TorrentLogLayer.with_filter(torrent_filter).boxed();
    Ok((
        vec![broadcast, torrents],
        vec![broadcast_handle, torrent_handle],
    ))
}

/// Output format for the console and log-file layers. The HTTP API log broadcast is always JSON.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LogFormat {
    #[default]
    Text,
    Json,
}

/// How often the log file is rolled over. `Never` keeps appending to one file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LogRotation {
    #[default]
    Never,
    Hourly,
    Daily,
}

#[derive(Default)]
pub struct InitLoggingOptions<'a> {
    pub default_rust_log_value: Option<&'a str>,
    pub log_file: Option<&'a str>,
    pub log_file_rust_log: Option<&'a str>,
    pub log_file_rotation: LogRotation,
    /// How many rolled files to keep. `None` keeps them all. Needs a rotation.
    pub log_file_max_files: Option<usize>,
    pub log_format: LogFormat,
}

pub struct InitLoggingResult {
    /// Reads and changes the console log filter.
    pub log_filter: LogFilterHandle,
    pub line_broadcast: LineBroadcast,
}

/// Custom text event formatter producing:
/// `YYYY-MM-DD HH:MM:SS LEVEL target: message field=value`
struct TextFormat;

impl<S, N> fmt::FormatEvent<S, N> for TextFormat
where
    S: tracing::Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> fmt::FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        ctx: &fmt::FmtContext<'_, S, N>,
        mut writer: fmt::format::Writer<'_>,
        event: &tracing::Event<'_>,
    ) -> std::fmt::Result {
        let ts = jiff::Timestamp::now().strftime("%Y-%m-%d %H:%M:%S");
        let meta = event.metadata();
        let level = *meta.level();

        if writer.has_ansi_escapes() {
            let color = match level {
                tracing::Level::TRACE => "35",
                tracing::Level::DEBUG => "34",
                tracing::Level::INFO => "32",
                tracing::Level::WARN => "33",
                tracing::Level::ERROR => "31",
            };
            write!(
                writer,
                "\x1b[2m{ts}\x1b[0m \x1b[{color}m{level}\x1b[0m \x1b[2m{}:\x1b[0m ",
                meta.target()
            )?;
        } else {
            write!(writer, "{ts} {level} {}: ", meta.target())?;
        }

        if let Some(scope) = ctx.event_scope() {
            let mut seen = false;
            for span in scope.from_root() {
                seen = true;
                write!(writer, "{}", span.metadata().name())?;
                let ext = span.extensions();
                if let Some(fields) = ext.get::<fmt::FormattedFields<N>>()
                    && !fields.is_empty()
                {
                    write!(writer, "{{{fields}}}")?;
                }
                write!(writer, ":")?;
            }
            if seen {
                write!(writer, " ")?;
            }
        }

        ctx.field_format().format_fields(writer.by_ref(), event)?;
        writeln!(writer)
    }
}

/// A text or JSON formatting layer, boxed so both formats share one type.
fn fmt_layer<S, W>(format: LogFormat, writer: W, ansi: bool) -> Box<dyn Layer<S> + Send + Sync>
where
    S: tracing::Subscriber + for<'a> LookupSpan<'a>,
    W: for<'a> MakeWriter<'a> + Send + Sync + 'static,
{
    let layer = fmt::layer::<S>().with_ansi(ansi).with_writer(writer);
    match format {
        LogFormat::Text => layer.event_format(TextFormat).boxed(),
        LogFormat::Json => layer.json().boxed(),
    }
}

/// Open the log file, rolling it over when a rotation is set. A rolled file is named
/// `<file name>.<date>`, e.g. `rtbit.log.2026-10-17`.
fn open_log_file(
    path: &str,
    rotation: LogRotation,
    max_files: Option<usize>,
) -> anyhow::Result<tracing_appender::rolling::RollingFileAppender> {
    let path = Path::new(path);
    let directory = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .with_context(|| format!("invalid log file path {path:?}"))?;

    let rotation = match rotation {
        LogRotation::Never => tracing_appender::rolling::Rotation::NEVER,
        LogRotation::Hourly => tracing_appender::rolling::Rotation::HOURLY,
        LogRotation::Daily => tracing_appender::rolling::Rotation::DAILY,
    };
    let mut builder = tracing_appender::rolling::RollingFileAppender::builder()
        .rotation(rotation)
        .filename_prefix(file_name);
    if let Some(max_files) = max_files {
        builder = builder.max_log_files(max_files);
    }
    builder
        .build(directory)
        .with_context(|| format!("error opening log file {:?}", path.display()))
}

/// The uTP socket warns "couldn't set UDP rcv buf size" on every start when the
/// kernel caps the requested buffer (e.g. a container with the default
/// `net.core.rmem_max`). It is harmless, so the default filters only show errors
/// from that module; an explicit RUST_LOG still wins. To get the full buffer set
/// `net.core.rmem_max` (see docs).
const UTP_RCVBUF_QUIET: &str = "librqbit_utp::socket=error";

#[inline(never)]
pub fn init_logging(opts: InitLoggingOptions) -> anyhow::Result<InitLoggingResult> {
    if opts.log_file.is_none()
        && (opts.log_file_rotation != LogRotation::Never || opts.log_file_max_files.is_some())
    {
        anyhow::bail!("log file rotation needs a log file (--log-file)");
    }
    if opts.log_file_max_files.is_some() && opts.log_file_rotation == LogRotation::Never {
        anyhow::bail!("--log-file-max-files needs --log-file-rotation hourly or daily");
    }

    let stderr_filter = if std::env::var_os(EnvFilter::DEFAULT_ENV).is_some() {
        EnvFilter::builder()
            .with_default_directive(
                opts.default_rust_log_value
                    .unwrap_or("info")
                    .parse()
                    .context("can't parse provided rust_log value")?,
            )
            .from_env()
            .context("invalid RUST_LOG value")?
    } else {
        EnvFilter::builder()
            .parse(format!(
                "{},{UTP_RCVBUF_QUIET}",
                opts.default_rust_log_value.unwrap_or("info")
            ))
            .context("can't parse provided rust_log value")?
    };

    let initial_filter = stderr_filter.to_string();
    let (stderr_filter, reload_stderr_filter) =
        tracing_subscriber::reload::Layer::new(stderr_filter);

    let (line_sub, line_broadcast) = Subscriber::new();

    let file_layer = match opts.log_file {
        Some(log_file) => {
            let appender =
                open_log_file(log_file, opts.log_file_rotation, opts.log_file_max_files)?;
            Some(
                fmt_layer(opts.log_format, appender, false).with_filter(
                    EnvFilter::builder()
                        .parse(opts.log_file_rust_log.map_or_else(
                            || format!("info,librtbit=debug,{UTP_RCVBUF_QUIET}"),
                            str::to_owned,
                        ))
                        .context("can't parse log-file-rust-log")?,
                ),
            )
        }
        None => None,
    };

    let (webui_layers, webui_filters) = webui_log_layers(&initial_filter, line_sub)?;

    let layered = tracing_subscriber::registry()
        // WebUI log views: the `/stream_logs` broadcast and the per-torrent logs.
        .with(webui_layers)
        // Log file layer, if one was requested.
        .with(file_layer)
        // Console logging layer.
        .with(fmt_layer(opts.log_format, std::io::stdout, true).with_filter(stderr_filter))
        // Retained log history for the HTTP API.
        .with(RingLayer.with_filter(EnvFilter::builder().parse("info").unwrap()));

    #[cfg(feature = "tokio-console")]
    let console_layer = console_subscriber::spawn();

    #[cfg(feature = "tokio-console")]
    let layered = layered.with(console_layer);

    layered.try_init().context("can't init logging")?;

    let log_filter = LogFilterHandle::new(initial_filter, move |filter| {
        let parse = || {
            EnvFilter::builder()
                .parse(filter)
                .with_context(|| format!("invalid log filter {filter:?}"))
        };
        reload_stderr_filter
            .reload(parse()?)
            .context("cannot change the log filter")?;
        for handle in &webui_filters {
            handle
                .reload(parse()?)
                .context("cannot change the log filter")?;
        }
        eprintln!("setting RUST_LOG to {filter:?}");
        Ok(())
    });
    Ok(InitLoggingResult {
        log_filter,
        line_broadcast,
    })
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use tracing_subscriber::fmt::MakeWriter;

    use super::{LogRotation, open_log_file};

    #[test]
    fn never_rotation_appends_to_the_named_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rtbit.log");
        let mut appender = open_log_file(path.to_str().unwrap(), LogRotation::Never, None).unwrap();
        writeln!(appender, "first").unwrap();
        drop(appender);

        let mut appender = open_log_file(path.to_str().unwrap(), LogRotation::Never, None).unwrap();
        writeln!(appender, "second").unwrap();
        drop(appender);

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first\nsecond\n");
    }

    #[test]
    fn daily_rotation_writes_a_dated_file_next_to_the_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rtbit.log");
        let mut appender =
            open_log_file(path.to_str().unwrap(), LogRotation::Daily, Some(3)).unwrap();
        writeln!(appender, "entry").unwrap();
        drop(appender);

        assert!(
            !path.exists(),
            "the bare name is not written under rotation"
        );
        let names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names.len(), 1);
        assert!(names[0].starts_with("rtbit.log."), "got {names:?}");
    }

    /// Collects formatted log output in memory.
    #[derive(Clone, Default)]
    struct Captured(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl Write for Captured {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
        type Writer = Captured;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    fn log_one_event(format: super::LogFormat) -> String {
        use tracing_subscriber::prelude::*;

        let captured = Captured::default();
        let subscriber =
            tracing_subscriber::registry().with(super::fmt_layer(format, captured.clone(), false));
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(torrent_id = 7, "added torrent");
        });
        let bytes = captured.0.lock().unwrap().clone();
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn json_format_writes_one_json_object_per_event() {
        let output = log_one_event(super::LogFormat::Json);
        let lines: Vec<&str> = output.lines().collect();
        assert_eq!(lines.len(), 1, "output: {output:?}");
        let event: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(event["level"], "INFO");
        assert_eq!(event["fields"]["message"], "added torrent");
        assert_eq!(event["fields"]["torrent_id"], 7);
        assert!(event["timestamp"].is_string());
    }

    #[test]
    fn text_format_is_plain_text_without_ansi() {
        let output = log_one_event(super::LogFormat::Text);
        let line = output.trim_end_matches('\n');
        let rest = line
            .strip_suffix(" INFO librtbit::tracing_subscriber_config_utils::tests: added torrent torrent_id=7")
            .unwrap_or_else(|| panic!("unexpected format: {output:?}"));
        assert_eq!(rest.len(), 19, "expected YYYY-MM-DD HH:MM:SS, got {rest:?}");
        assert_eq!(&rest[4..5], "-");
        assert_eq!(&rest[7..8], "-");
        assert_eq!(&rest[10..11], " ");
        assert_eq!(&rest[13..14], ":");
        assert_eq!(&rest[16..17], ":");
        assert!(serde_json::from_str::<serde_json::Value>(output.trim()).is_err());
        assert!(!output.contains('\x1b'), "ANSI escapes with ansi=false");
    }

    #[test]
    fn line_broadcast_replays_history_then_streams_new_lines() {
        let (subscriber, broadcast) = super::Subscriber::new();
        let mut writer = subscriber.make_writer();
        writer.write_all(b"before\n").unwrap();

        let (history, mut receiver) = broadcast.subscribe();
        assert_eq!(history.into_iter().collect::<Vec<_>>(), ["before\n"]);

        writer.write_all(b"after\n").unwrap();
        assert_eq!(receiver.try_recv().unwrap(), "after\n");
    }

    /// A subscriber with only the WebUI log layers, at the default `info`.
    fn webui_subscriber() -> (
        impl tracing::Subscriber + Send + Sync,
        super::LineBroadcast,
        Vec<
            tracing_subscriber::reload::Handle<
                tracing_subscriber::EnvFilter,
                tracing_subscriber::Registry,
            >,
        >,
    ) {
        use tracing_subscriber::prelude::*;
        let (line_sub, broadcast) = super::Subscriber::new();
        let (layers, handles) = super::webui_log_layers("info", line_sub).unwrap();
        (
            tracing_subscriber::registry().with(layers),
            broadcast,
            handles,
        )
    }

    fn history_lines(broadcast: &super::LineBroadcast) -> Vec<serde_json::Value> {
        let (history, _rx) = broadcast.subscribe();
        history
            .iter()
            .map(|line| serde_json::from_slice(line).unwrap())
            .collect()
    }

    /// The regression behind "server logs empty" and "per-torrent logs empty":
    /// the torrent span is opened and the events fire before any WebUI client
    /// connects, at the default `info`. Both views must still have them.
    #[test]
    fn server_and_torrent_logs_are_captured_before_any_client_connects() {
        const TORRENT: usize = 4242;
        let (subscriber, broadcast, _handles) = webui_subscriber();
        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::debug_span!(target: "librtbit::session", "torrent", id = TORRENT);
            span.in_scope(|| {
                tracing::debug!(target: "librtbit::torrent_state", piece = 3, "checked piece");
                tracing::info!(target: "librtbit::torrent_state", "torrent is live");
            });
            tracing::info!(target: "librtbit::session", "outside any torrent");

            // Server log history, read by the first client to connect.
            let lines = history_lines(&broadcast);
            let messages: Vec<&str> = lines
                .iter()
                .map(|l| l["fields"]["message"].as_str().unwrap())
                .collect();
            assert_eq!(
                messages,
                ["checked piece", "torrent is live", "outside any torrent"]
            );
            assert_eq!(lines[0]["level"], "DEBUG");
            assert_eq!(lines[0]["span"]["name"], "torrent");
            assert_eq!(lines[0]["span"]["id"], TORRENT);

            // The torrent's own ring: only its events, with the span context.
            let entries = crate::log_ring::torrent_logs().since(TORRENT, None);
            let messages: Vec<&str> = entries
                .iter()
                .map(|e| e.fields["message"].as_str().unwrap())
                .collect();
            assert_eq!(messages, ["checked piece", "torrent is live"]);
            assert_eq!(entries[0].level, "DEBUG");
            assert_eq!(entries[0].target, "librtbit::torrent_state");
            assert_eq!(entries[0].fields["piece"], 3);
            assert_eq!(entries[0].spans[0]["name"], "torrent");
            assert_eq!(entries[0].spans[0]["id"], TORRENT);
            assert!(
                entries[0].timestamp.ends_with('Z'),
                "{}",
                entries[0].timestamp
            );
            assert!(entries[1].id > entries[0].id);

            // Dropping the torrent (its span closes) frees its history.
            drop(span);
            assert!(
                crate::log_ring::torrent_logs()
                    .since(TORRENT, None)
                    .is_empty()
            );
        });
    }

    /// Setting the log level at runtime (`POST /rust_log`) reaches the WebUI
    /// log views, so `trace` shows up there too.
    #[test]
    fn runtime_log_filter_reaches_the_webui_log_views() {
        const TORRENT: usize = 4243;
        let (subscriber, broadcast, handles) = webui_subscriber();
        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::debug_span!(target: "librtbit::session", "torrent", id = TORRENT);
            span.in_scope(|| tracing::trace!(target: "librtbit::peer", "dropped at info"));
            for handle in &handles {
                handle
                    .reload(tracing_subscriber::EnvFilter::new("trace"))
                    .unwrap();
            }
            span.in_scope(|| tracing::trace!(target: "librtbit::peer", "kept at trace"));

            let messages: Vec<String> = history_lines(&broadcast)
                .iter()
                .map(|l| l["fields"]["message"].as_str().unwrap().to_owned())
                .collect();
            assert_eq!(messages, ["kept at trace"]);
            let entries = crate::log_ring::torrent_logs().since(TORRENT, None);
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].fields["message"], "kept at trace");
            assert_eq!(entries[0].level, "TRACE");
        });
    }
}
