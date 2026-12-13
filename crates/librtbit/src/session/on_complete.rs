//! Actions run on torrent events (added, completed, removed): an
//! operator-supplied program or shell command and/or a webhook that receives a
//! JSON POST.
//!
//! Both run detached from the torrent's lifecycle. Failures are logged and never
//! affect the torrent itself.

use std::{path::PathBuf, time::Duration};

use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use super::{Session, TorrentId};

/// How long a webhook POST may take before it is abandoned.
const WEBHOOK_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the on-complete command may run before it is killed.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(300);

/// One event's external program and/or webhook.
///
/// Set either `command` (run through the platform shell: `sh -c` on Unix,
/// `cmd /C` on Windows) or `program` with `args` (run directly, no shell).
/// `program` wins when both are set. Both forms expand the WebUI-compatible
/// placeholders (`%N`, `%F`, ...; see [`TorrentEvent::expand`]) and receive the
/// `RTBIT_*` variables in their environment.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct HookAction {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_url: Option<String>,
}

impl HookAction {
    pub fn is_enabled(&self) -> bool {
        self.command.is_some() || self.program.is_some() || self.webhook_url.is_some()
    }

    fn is_empty(&self) -> bool {
        !self.is_enabled() && self.args.is_empty()
    }
}

/// Configuration for the torrent event hooks. All fields are optional; the
/// hooks are inert when nothing is set.
///
/// The top-level `command`/`program`/`args`/`webhook_url` fire on completion
/// (kept flat for compatibility); `on_added` and `on_removed` fire when a
/// torrent is added to or deleted from the session.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct OnCompleteHook {
    /// Extract `.zip`, `.tar`, `.tar.gz` and `.tgz` archives found in the
    /// torrent's output folder after download completes. Default `false`.
    #[serde(default)]
    pub auto_extract: bool,
    /// When `auto_extract` is on, place extracted files in a subfolder named
    /// after the archive (without the extension) instead of directly in the
    /// output folder. Default `false`.
    #[serde(default)]
    pub extract_to_subfolder: bool,
    /// Shell command run on completion (see [`HookAction::command`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Program run directly on completion, with `args` (see [`HookAction`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// URL that receives a JSON body (see [`TorrentEvent`]) via POST.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_url: Option<String>,
    /// Run when a torrent is added.
    #[serde(default, skip_serializing_if = "HookAction::is_empty")]
    pub on_added: HookAction,
    /// Run when a torrent is removed.
    #[serde(default, skip_serializing_if = "HookAction::is_empty")]
    pub on_removed: HookAction,
}

impl OnCompleteHook {
    /// Whether anything at all is configured (used to decide persistence).
    pub fn is_enabled(&self) -> bool {
        self.is_complete_enabled() || self.on_added.is_enabled() || self.on_removed.is_enabled()
    }

    pub(crate) fn is_complete_enabled(&self) -> bool {
        self.auto_extract || self.completed_action().is_enabled()
    }

    fn completed_action(&self) -> HookAction {
        HookAction {
            command: self.command.clone(),
            program: self.program.clone(),
            args: self.args.clone(),
            webhook_url: self.webhook_url.clone(),
        }
    }
}

impl Session {
    /// Replace the event hooks. Applies to events after the call.
    pub fn set_on_complete_hook(&self, hook: OnCompleteHook) {
        *self.on_complete.write() = hook;
    }

    /// The current event hooks.
    pub fn on_complete_hook(&self) -> OnCompleteHook {
        self.on_complete.read().clone()
    }
}

/// Extra torrent facts used only for placeholder expansion.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventDetails {
    pub category: Option<String>,
    pub tags: Vec<String>,
    pub save_path: PathBuf,
    pub content_path: PathBuf,
    /// The torrent's top folder; empty for a single-file torrent.
    pub root_path: Option<PathBuf>,
    pub file_count: usize,
    pub total_size: u64,
    pub tracker: Option<String>,
}

/// The event describing one torrent's added/completed/removed transition.
/// Serialized as the webhook body.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct TorrentEvent {
    pub event: &'static str,
    pub id: TorrentId,
    pub info_hash: String,
    pub name: Option<String>,
    pub output_folder: PathBuf,
    /// Unix timestamp (seconds) of the completion. Only on completion events.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<u64>,
    #[serde(skip)]
    pub details: EventDetails,
}

/// Kept for callers of the original on-complete API.
pub type CompletedTorrent = TorrentEvent;

impl TorrentEvent {
    pub const EVENT: &'static str = "torrent_completed";
    pub const ADDED: &'static str = "torrent_added";
    pub const REMOVED: &'static str = "torrent_removed";

    pub fn new(
        id: TorrentId,
        info_hash: String,
        name: Option<String>,
        output_folder: PathBuf,
        completed_at: u64,
    ) -> Self {
        Self::with_event(Self::EVENT, id, info_hash, name, output_folder).completed_at(completed_at)
    }

    pub fn with_event(
        event: &'static str,
        id: TorrentId,
        info_hash: String,
        name: Option<String>,
        output_folder: PathBuf,
    ) -> Self {
        Self {
            event,
            id,
            info_hash,
            name,
            details: EventDetails {
                save_path: output_folder.clone(),
                content_path: output_folder.clone(),
                ..Default::default()
            },
            output_folder,
            completed_at: None,
        }
    }

    fn completed_at(mut self, at: u64) -> Self {
        self.completed_at = Some(at);
        self
    }

    /// Build an event from a live handle, filling the placeholder details.
    pub(crate) fn from_handle(
        event: &'static str,
        handle: &crate::torrent_state::ManagedTorrentHandle,
    ) -> Self {
        let name = handle.name();
        let output_folder = handle.output_folder();
        let save_path = handle
            .output_folder_root()
            .unwrap_or_else(|| output_folder.clone());
        let (file_count, total_size) = handle
            .with_metadata(|m| (m.file_infos.len(), m.lengths().total_length()))
            .unwrap_or((0, 0));
        let content_path = match &name {
            Some(n) => save_path.join(n),
            None => output_folder.clone(),
        };
        let shared = handle.shared();
        let mut trackers: Vec<String> = shared
            .trackers
            .read()
            .iter()
            .map(|u| u.to_string())
            .collect();
        trackers.sort();
        let mut ev = Self::with_event(
            event,
            handle.id(),
            handle.info_hash().as_string(),
            name,
            output_folder,
        );
        ev.details = EventDetails {
            category: shared.category.read().clone(),
            tags: shared.tags.read().iter().cloned().collect(),
            root_path: (file_count > 1).then(|| content_path.clone()),
            save_path,
            content_path,
            file_count,
            total_size,
            tracker: trackers.into_iter().next(),
        };
        ev
    }

    /// Environment passed to the command.
    pub fn env(&self) -> Vec<(&'static str, String)> {
        let mut env = vec![
            ("RTBIT_EVENT", self.event.to_owned()),
            ("RTBIT_TORRENT_ID", self.id.to_string()),
            ("RTBIT_INFO_HASH", self.info_hash.clone()),
            ("RTBIT_TORRENT_NAME", self.name.clone().unwrap_or_default()),
            (
                "RTBIT_OUTPUT_FOLDER",
                self.output_folder.to_string_lossy().into_owned(),
            ),
        ];
        if let Some(at) = self.completed_at {
            env.push(("RTBIT_COMPLETED_AT", at.to_string()));
        }
        env
    }

    /// Expand the WebUI-compatible placeholders in `s`: `%N` name, `%L`
    /// category, `%G` tags (comma-separated), `%F` content path, `%R` root
    /// path, `%D` save path, `%C` file count, `%Z` size in bytes, `%T` current
    /// tracker, `%I` v1 info hash, `%J` v2 info hash (always empty), `%K`
    /// torrent ID (the v1 info hash). Unknown `%x` sequences stay as they are.
    /// Expansion runs before `cmd` sees the line, so on Windows a `%VAR%`
    /// whose name starts with a placeholder letter (such as `%RTBIT_...%`) is
    /// expanded as a placeholder; read the environment another way there.
    pub fn expand(&self, s: &str) -> String {
        let d = &self.details;
        let path = |p: &PathBuf| p.to_string_lossy().into_owned();
        let mut out = String::with_capacity(s.len());
        let mut chars = s.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '%' {
                out.push(c);
                continue;
            }
            let value = match chars.peek() {
                Some('N') => self.name.clone().unwrap_or_default(),
                Some('L') => d.category.clone().unwrap_or_default(),
                Some('G') => d.tags.join(","),
                Some('F') => path(&d.content_path),
                Some('R') => d.root_path.as_ref().map(path).unwrap_or_default(),
                Some('D') => path(&d.save_path),
                Some('C') => d.file_count.to_string(),
                Some('Z') => d.total_size.to_string(),
                Some('T') => d.tracker.clone().unwrap_or_default(),
                Some('I') | Some('K') => self.info_hash.clone(),
                Some('J') => String::new(),
                _ => {
                    out.push('%');
                    continue;
                }
            };
            chars.next();
            out.push_str(&value);
        }
        out
    }
}

/// Run every configured completion action for one torrent. Errors are logged.
///
/// Order: extraction first (so downstream scripts see extracted files), then
/// the user's command, then the webhook.
pub(crate) async fn run(hook: OnCompleteHook, client: reqwest::Client, event: TorrentEvent) {
    if hook.auto_extract {
        let count = crate::extract::extract_archives_in_folder(
            event.output_folder.clone(),
            hook.extract_to_subfolder,
        )
        .await;
        if count > 0 {
            info!(id = event.id, count, "auto-extract finished");
        }
    }
    run_action(&hook.completed_action(), &client, &event).await;
}

/// Run one event's program and webhook. Errors are logged.
pub(crate) async fn run_action(
    action: &HookAction,
    client: &reqwest::Client,
    event: &TorrentEvent,
) {
    if let Some(cmd) = build_command(action, event) {
        run_command(cmd, event.event, event.id, COMMAND_TIMEOUT).await;
    }

    if let Some(url) = &action.webhook_url {
        match client
            .post(url)
            .timeout(WEBHOOK_TIMEOUT)
            .json(event)
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {
                debug!(id = event.id, event = event.event, "hook webhook delivered");
            }
            Ok(resp) => {
                warn!(id = event.id, event = event.event, status = %resp.status(), "hook webhook rejected");
            }
            Err(e) => warn!(
                id = event.id,
                event = event.event,
                "hook webhook failed: {e:#}"
            ),
        }
    }
}

/// Windows `CREATE_NO_WINDOW`: never flash a console for a hook.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Build the child process for an action, or `None` when it has no program.
fn build_command(action: &HookAction, event: &TorrentEvent) -> Option<tokio::process::Command> {
    let mut cmd = if let Some(program) = &action.program {
        let mut c = tokio::process::Command::new(event.expand(program));
        c.args(action.args.iter().map(|a| event.expand(a)));
        c
    } else {
        shell_command(&event.expand(action.command.as_deref()?))
    };
    cmd.envs(event.env())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    Some(cmd)
}

#[cfg(not(windows))]
fn shell_command(command: &str) -> tokio::process::Command {
    let mut c = tokio::process::Command::new("sh");
    c.arg("-c").arg(command);
    c
}

#[cfg(windows)]
fn shell_command(command: &str) -> tokio::process::Command {
    let mut c = tokio::process::Command::new("cmd");
    // Pass the line verbatim: cmd does its own parsing, and the default
    // argument quoting would mangle quotes the user wrote.
    c.arg("/C").raw_arg(command);
    c
}

/// Run the child, logging its exit and output. The child is killed if it
/// outlives `timeout`, so a hung script cannot hold resources indefinitely.
async fn run_command(
    mut cmd: tokio::process::Command,
    event: &'static str,
    id: TorrentId,
    timeout: Duration,
) {
    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            warn!(id, event, "failed to start hook command: {e:#}");
            return;
        }
    };
    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(out)) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            let (stdout, stderr) = (stdout.trim(), stderr.trim());
            if out.status.success() {
                info!(id, event, stdout, stderr, "hook command finished");
            } else {
                warn!(id, event, status = ?out.status, stdout, stderr, "hook command exited unsuccessfully");
            }
        }
        Ok(Err(e)) => warn!(id, event, "hook command failed: {e:#}"),
        Err(_) => warn!(id, event, ?timeout, "hook command timed out and was killed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(name: Option<&str>) -> TorrentEvent {
        TorrentEvent::new(
            7,
            "aabbcc".to_owned(),
            name.map(str::to_owned),
            PathBuf::from("/downloads/movies"),
            1_700_000_000,
        )
    }

    fn detailed(event: &'static str) -> TorrentEvent {
        let mut ev = TorrentEvent::with_event(
            event,
            7,
            "aabbcc".to_owned(),
            Some("Movie".to_owned()),
            PathBuf::from("/downloads/movies/Movie"),
        );
        ev.details = EventDetails {
            category: Some("films".into()),
            tags: vec!["hd".into(), "new".into()],
            save_path: PathBuf::from("/downloads/movies"),
            content_path: PathBuf::from("/downloads/movies/Movie"),
            root_path: Some(PathBuf::from("/downloads/movies/Movie")),
            file_count: 3,
            total_size: 4096,
            tracker: Some("http://tracker.example/announce".into()),
        };
        ev
    }

    #[tokio::test]
    async fn command_is_killed_after_timeout() {
        let action = HookAction {
            command: Some(if cfg!(windows) {
                "ping -n 30 127.0.0.1 > NUL".into()
            } else {
                "sleep 30".into()
            }),
            ..Default::default()
        };
        let cmd = build_command(&action, &sample(None)).unwrap();
        let started = std::time::Instant::now();
        run_command(cmd, "test", 1, Duration::from_millis(200)).await;
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn disabled_by_default() {
        assert!(!OnCompleteHook::default().is_enabled());
        let command_only = OnCompleteHook {
            command: Some("true".into()),
            ..Default::default()
        };
        assert!(command_only.is_enabled());
        let added_only = OnCompleteHook {
            on_added: HookAction {
                program: Some("x".into()),
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(added_only.is_enabled());
        assert!(!added_only.is_complete_enabled());
    }

    #[test]
    fn old_settings_json_still_parses_and_round_trips() {
        let old = serde_json::json!({"auto_extract": false, "extract_to_subfolder": false, "command": "x"});
        let hook: OnCompleteHook = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(hook.command.as_deref(), Some("x"));
        assert_eq!(serde_json::to_value(&hook).unwrap(), old);
    }

    #[test]
    fn env_carries_torrent_identity() {
        let env: std::collections::HashMap<_, _> =
            sample(Some("Movie")).env().into_iter().collect();
        assert_eq!(env["RTBIT_EVENT"], "torrent_completed");
        assert_eq!(env["RTBIT_TORRENT_ID"], "7");
        assert_eq!(env["RTBIT_INFO_HASH"], "aabbcc");
        assert_eq!(env["RTBIT_TORRENT_NAME"], "Movie");
        assert_eq!(env["RTBIT_OUTPUT_FOLDER"], "/downloads/movies");
        assert_eq!(env["RTBIT_COMPLETED_AT"], "1700000000");
    }

    #[test]
    fn env_name_is_empty_when_unknown() {
        let env: std::collections::HashMap<_, _> = sample(None).env().into_iter().collect();
        assert_eq!(env["RTBIT_TORRENT_NAME"], "");
    }

    #[test]
    fn webhook_body_shape() {
        let json = serde_json::to_value(sample(Some("Movie"))).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "event": "torrent_completed",
                "id": 7,
                "info_hash": "aabbcc",
                "name": "Movie",
                "output_folder": "/downloads/movies",
                "completed_at": 1_700_000_000u64,
            })
        );
        let added = serde_json::to_value(detailed(TorrentEvent::ADDED)).unwrap();
        assert_eq!(added["event"], "torrent_added");
        assert!(added.get("completed_at").is_none());
    }

    #[test]
    fn placeholders_expand() {
        let ev = detailed(TorrentEvent::EVENT);
        let p = |s: &str| PathBuf::from(s).to_string_lossy().into_owned();
        assert_eq!(
            ev.expand("%N|%L|%G|%F|%R|%D|%C|%Z|%T|%I|%J|%K"),
            format!(
                "Movie|films|hd,new|{}|{}|{}|3|4096|http://tracker.example/announce|aabbcc||aabbcc",
                p("/downloads/movies/Movie"),
                p("/downloads/movies/Movie"),
                p("/downloads/movies"),
            )
        );
        assert_eq!(ev.expand("100% %X %"), "100% %X %");
        let mut single = ev.clone();
        single.details.root_path = None;
        assert_eq!(single.expand("[%R]"), "[]");
    }

    /// Runs `action` for `event` and returns what the hook wrote to `out`.
    async fn run_and_read(
        action: HookAction,
        event: TorrentEvent,
        out: &std::path::Path,
    ) -> String {
        run_action(&action, &reqwest::Client::new(), &event).await;
        std::fs::read_to_string(out).unwrap().trim().to_owned()
    }

    /// A shell line that writes the env hash, the expanded name and the event
    /// into `out`.
    fn shell_line(out: &std::path::Path) -> String {
        if cfg!(windows) {
            // `%RTBIT_...%` would hit the `%R` placeholder, so read the
            // environment through PowerShell, run via `cmd /C`.
            format!(
                "powershell -NoProfile -Command \"Set-Content -NoNewline -LiteralPath '{}' -Value ($env:RTBIT_INFO_HASH + '|%N|' + $env:RTBIT_EVENT)\"",
                out.display()
            )
        } else {
            format!(
                "printf '%s|%s|%s' \"$RTBIT_INFO_HASH\" '%N' \"$RTBIT_EVENT\" > '{}'",
                out.display()
            )
        }
    }

    async fn check_shell_event(event: &'static str) {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.txt");
        let action = HookAction {
            command: Some(shell_line(&out)),
            ..Default::default()
        };
        assert_eq!(
            run_and_read(action, detailed(event), &out).await,
            format!("aabbcc|Movie|{event}")
        );
    }

    #[tokio::test]
    async fn shell_hook_runs_on_added() {
        check_shell_event(TorrentEvent::ADDED).await;
    }

    #[tokio::test]
    async fn shell_hook_runs_on_completed() {
        check_shell_event(TorrentEvent::EVENT).await;
    }

    #[tokio::test]
    async fn shell_hook_runs_on_removed() {
        check_shell_event(TorrentEvent::REMOVED).await;
    }

    #[tokio::test]
    async fn completed_hook_uses_flat_fields() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.txt");
        let hook = OnCompleteHook {
            command: Some(shell_line(&out)),
            ..Default::default()
        };
        run(hook, reqwest::Client::new(), detailed(TorrentEvent::EVENT)).await;
        assert_eq!(
            std::fs::read_to_string(&out).unwrap().trim(),
            "aabbcc|Movie|torrent_completed"
        );
    }

    /// `program` + `args` runs with no shell: an argument with spaces and
    /// shell metacharacters arrives as one literal argument.
    #[tokio::test]
    async fn program_runs_without_shell() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.txt");
        let out_s = out.to_string_lossy().into_owned();
        let action = if cfg!(windows) {
            // powershell is a program here, not a shell wrapper of ours.
            HookAction {
                program: Some("powershell".into()),
                args: vec![
                    "-NoProfile".into(),
                    "-Command".into(),
                    "Set-Content -NoNewline -LiteralPath $args[0] -Value $args[1]".into(),
                    out_s,
                    "%N; $(x) %C".into(),
                ],
                ..Default::default()
            }
        } else {
            HookAction {
                program: Some("sh".into()),
                args: vec![
                    "-c".into(),
                    "printf '%s' \"$2\" > \"$1\"".into(),
                    "sh".into(),
                    out_s,
                    "%N; $(x) %C".into(),
                ],
                ..Default::default()
            }
        };
        assert_eq!(
            run_and_read(action, detailed(TorrentEvent::ADDED), &out).await,
            "Movie; $(x) 3"
        );
    }
}
