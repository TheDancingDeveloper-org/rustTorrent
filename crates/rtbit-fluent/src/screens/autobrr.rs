//! Autobrr screen: IRC network status, the networks, indexer definitions and
//! filters (edited as JSON, with templates for new entries), a "Test filter"
//! dry run, and the live release feed showing what was grabbed or rejected
//! and why.
//!
//! Calls run on the bridge's tokio runtime. While the screen is open the feed
//! is polled every few seconds for new events.

use std::time::Duration;

use fluent_core::{AsyncResource, ThemeProvider as _};
use fluent_layout::{DataColumn, DataRow, DataTable, MessageBar, MessageIntent};
use fluent_primitives::{Button, ButtonAppearance, Label, LabelSize, TextInput, Textarea};
use gpui::{
    AsyncApp, ClickEvent, Context, Entity, IntoElement, Render, SharedString, Task, WeakEntity,
    Window, div, prelude::*, px,
};
use rtbit_client::{AutobrrEvent, AutobrrFilterTest, AutobrrNetworkStatus, Error};
use rtbit_ui_core::map_error;

use crate::bridge::Bridge;
use crate::widgets::sidebar::{heading, muted};

/// Feed rows fetched per load.
pub const FEED_LIMIT: usize = 200;
/// How often the open screen polls for new events.
pub const POLL_INTERVAL: Duration = Duration::from_secs(5);

/// The three kinds of configuration the editor handles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigKind {
    Networks,
    Indexers,
    Filters,
}

impl ConfigKind {
    pub const ALL: [Self; 3] = [Self::Networks, Self::Indexers, Self::Filters];

    /// The path segment under `/autobrr/`.
    #[must_use]
    pub fn path(self) -> &'static str {
        match self {
            Self::Networks => "networks",
            Self::Indexers => "indexers",
            Self::Filters => "filters",
        }
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Networks => "IRC networks",
            Self::Indexers => "Indexers",
            Self::Filters => "Filters",
        }
    }

    /// A starting point for a new entry, with every commonly used field.
    #[must_use]
    pub fn template(self) -> serde_json::Value {
        match self {
            Self::Networks => serde_json::json!({
                "id": "mytracker",
                "name": "My tracker",
                "enabled": true,
                "server": "irc.example.org",
                "port": 6697,
                "tls": true,
                "nick": "me_autodl",
                "nickserv_password": null,
                "sasl": false,
                "connect_commands": ["PRIVMSG Inviter :!invite me IRCKEY"],
                "channels": [{ "name": "#announce" }],
                "rate_limit_ms": 500
            }),
            Self::Indexers => serde_json::json!({
                "id": "mytracker",
                "name": "My tracker",
                "enabled": true,
                "network_id": "mytracker",
                "channels": ["#announce"],
                "announcers": ["Announcer"],
                "patterns": [
                    "^New: (?P<torrentName>.+) \\[(?P<category>[^\\]]+)\\] (?P<size>[\\d.]+ \\w+) https://\\S+/(?P<torrentId>\\d+)$"
                ],
                "download_url_template": "https://tracker.example/download/{torrentId}/{passkey}",
                "settings": { "passkey": "" },
                "headers": {}
            }),
            Self::Filters => serde_json::json!({
                "id": "uhd-movies",
                "name": "UHD movies",
                "enabled": true,
                "priority": 0,
                "indexers": [],
                "match_releases": ["*2160p*"],
                "except_releases": ["*CAM*"],
                "use_regex": false,
                "match_categories": ["Movies"],
                "freeleech_only": false,
                "min_size": "5 GB",
                "max_size": "80 GB",
                "resolutions": ["2160p"],
                "sources": [],
                "codecs": [],
                "hdr": [],
                "years": null,
                "max_downloads": 5,
                "max_downloads_window": "day",
                "dedupe": true,
                "actions": {
                    "category": "movies",
                    "tags": ["autobrr"],
                    "paused": false,
                    "reannounce_retries": 10
                },
                "webhooks": []
            }),
        }
    }
}

/// Parse the editor text into the id and body to PUT. The id comes from the
/// body's `id` field.
pub fn parse_editor(text: &str) -> Result<(String, serde_json::Value), String> {
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("Invalid JSON: {e}"))?;
    if !value.is_object() {
        return Err("The entry must be a JSON object.".to_owned());
    }
    let id = value
        .get("id")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    if id.is_empty() {
        return Err("The entry needs an \"id\".".to_owned());
    }
    Ok((id, value))
}

/// The `id` and display name of a listed entry.
#[must_use]
pub fn entry_title(entry: &serde_json::Value) -> (String, String) {
    let id = entry
        .get("id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let name = entry
        .get("name")
        .and_then(serde_json::Value::as_str)
        .filter(|n| !n.is_empty())
        .unwrap_or(&id)
        .to_owned();
    (id, name)
}

/// The feed's status column.
#[must_use]
pub fn status_label(status: &str) -> &'static str {
    match status {
        "grabbed" => "Grabbed",
        "rejected" => "Rejected",
        "error" => "Error",
        "dry_run" => "Dry run",
        _ => "Unknown",
    }
}

/// `HH:MM:SS` UTC of a unix time, the feed's time column.
#[must_use]
pub fn format_time(unix: i64) -> String {
    let secs = unix.rem_euclid(86_400);
    format!(
        "{:02}:{:02}:{:02}",
        secs / 3600,
        (secs / 60) % 60,
        secs % 60
    )
}

/// One line per network for the status list.
#[must_use]
pub fn network_line(s: &AutobrrNetworkStatus) -> String {
    let state = if s.connected {
        if s.joined.is_empty() {
            "connected".to_owned()
        } else {
            format!("in {}", s.joined.join(", "))
        }
    } else {
        "disconnected".to_owned()
    };
    match &s.last_error {
        Some(err) if !s.connected => format!("{} · {state} · {err}", s.network_id),
        _ => format!("{} · {state}", s.network_id),
    }
}

/// Put newly polled events (newest first) in front of the feed, capped.
pub fn merge_events(feed: &mut Vec<AutobrrEvent>, mut newer: Vec<AutobrrEvent>) {
    newer.retain(|e| !feed.iter().any(|f| f.id == e.id));
    newer.append(feed);
    newer.truncate(FEED_LIMIT);
    *feed = newer;
}

/// Everything the screen shows, loaded together.
#[derive(Debug, Clone, Default)]
pub struct AutobrrSnapshot {
    pub statuses: Vec<AutobrrNetworkStatus>,
    pub networks: Vec<serde_json::Value>,
    pub indexers: Vec<serde_json::Value>,
    pub filters: Vec<serde_json::Value>,
    pub events: Vec<AutobrrEvent>,
}

impl AutobrrSnapshot {
    #[must_use]
    pub fn entries(&self, kind: ConfigKind) -> &[serde_json::Value] {
        match kind {
            ConfigKind::Networks => &self.networks,
            ConfigKind::Indexers => &self.indexers,
            ConfigKind::Filters => &self.filters,
        }
    }
}

pub struct AutobrrScreen {
    snapshot: AsyncResource<AutobrrSnapshot, String>,
    kind: ConfigKind,
    /// The editor is open on an entry (or a new one) of `kind`.
    editing: bool,
    editor: Entity<Textarea>,
    test_input: Entity<TextInput>,
    test_result: Option<AutobrrFilterTest>,
    selected_event: Option<i64>,
    /// Events polled since the last full load, newest first.
    polled: Vec<AutobrrEvent>,
    /// Network status from the last poll, newer than the snapshot's.
    polled_statuses: Option<Vec<AutobrrNetworkStatus>>,
    busy: bool,
    error: Option<String>,
    _load: Option<Task<()>>,
    _call: Option<Task<()>>,
    _poll: Option<Task<()>>,
}

impl AutobrrScreen {
    #[must_use]
    pub fn new(cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|_| {
            Textarea::new()
                .rows(18)
                .accessible_name("Entry JSON")
                .placeholder("{ \"id\": \"...\" }")
        });
        let test_input = cx.new(|_| {
            TextInput::new().placeholder("Release name, e.g. Movie.2024.2160p.WEB-DL.DV.H.265-GRP")
        });
        Self {
            snapshot: AsyncResource::default(),
            kind: ConfigKind::Filters,
            editing: false,
            editor,
            test_input,
            test_result: None,
            selected_event: None,
            polled: Vec::new(),
            polled_statuses: None,
            busy: false,
            error: None,
            _load: None,
            _call: None,
            _poll: None,
        }
    }

    #[must_use]
    pub fn snapshot(&self) -> Option<&AutobrrSnapshot> {
        self.snapshot.ready_value()
    }

    #[must_use]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    #[must_use]
    pub fn kind(&self) -> ConfigKind {
        self.kind
    }

    #[must_use]
    pub fn editing(&self) -> bool {
        self.editing
    }

    #[must_use]
    pub fn test_result(&self) -> Option<&AutobrrFilterTest> {
        self.test_result.as_ref()
    }

    /// The feed as shown: polled events in front of the loaded ones.
    #[must_use]
    pub fn events(&self) -> Vec<AutobrrEvent> {
        let mut feed = self
            .snapshot()
            .map(|s| s.events.clone())
            .unwrap_or_default();
        merge_events(&mut feed, self.polled.clone());
        feed
    }

    fn statuses(&self) -> Option<&[AutobrrNetworkStatus]> {
        self.polled_statuses
            .as_deref()
            .or_else(|| self.snapshot().map(|s| s.statuses.as_slice()))
    }

    /// Load everything, and start polling the feed.
    pub fn load(&mut self, cx: &mut Context<Self>) {
        self.polled.clear();
        self.polled_statuses = None;
        self._load = Some(Bridge::load(
            self,
            cx,
            |screen| &mut screen.snapshot,
            |client| async move {
                let mut client = client.lock().await;
                Ok(AutobrrSnapshot {
                    statuses: client.autobrr_network_status().await?,
                    networks: client.autobrr_list("networks").await?,
                    indexers: client.autobrr_list("indexers").await?,
                    filters: client.autobrr_list("filters").await?,
                    events: client.autobrr_releases(None, FEED_LIMIT).await?,
                })
            },
        ));
        if self._poll.is_none() {
            self._poll = Some(
                cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                    loop {
                        cx.background_executor().timer(POLL_INTERVAL).await;
                        if this.update(cx, |this, cx| this.poll(cx)).is_err() {
                            return;
                        }
                    }
                }),
            );
        }
    }

    /// Fetch events newer than the newest shown, and the network status.
    fn poll(&mut self, cx: &mut Context<Self>) {
        let Some(snapshot) = self.snapshot() else {
            return;
        };
        let after = self
            .polled
            .first()
            .or_else(|| snapshot.events.first())
            .map(|e| e.id);
        let rx = cx.global::<Bridge>().call(move |client| async move {
            let mut client = client.lock().await;
            let events = client.autobrr_releases(after, FEED_LIMIT).await?;
            let statuses = client.autobrr_network_status().await?;
            Ok((events, statuses))
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if let Ok(Ok((events, statuses))) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    merge_events(&mut this.polled, events);
                    this.polled_statuses = Some(statuses);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn select_kind(&mut self, kind: ConfigKind, cx: &mut Context<Self>) {
        self.kind = kind;
        self.editing = false;
        self.error = None;
        cx.notify();
    }

    /// Open the editor with `value` (an existing entry or a template).
    fn open_editor(&mut self, value: &serde_json::Value, cx: &mut Context<Self>) {
        let text = serde_json::to_string_pretty(value).unwrap_or_default();
        self.editor.update(cx, |e, cx| e.set_value(text, cx));
        self.editing = true;
        self.error = None;
        cx.notify();
    }

    pub fn new_entry(&mut self, cx: &mut Context<Self>) {
        let template = self.kind.template();
        self.open_editor(&template, cx);
    }

    pub fn edit_entry(&mut self, id: &str, cx: &mut Context<Self>) {
        let entry = self.snapshot().and_then(|s| {
            s.entries(self.kind)
                .iter()
                .find(|e| entry_title(e).0 == id)
                .cloned()
        });
        if let Some(entry) = entry {
            self.open_editor(&entry, cx);
        }
    }

    pub fn cancel_edit(&mut self, cx: &mut Context<Self>) {
        self.editing = false;
        self.error = None;
        cx.notify();
    }

    /// Run a call that changes configuration, then reload.
    fn mutate<F, Fut>(&mut self, call: F, close_editor: bool, cx: &mut Context<Self>)
    where
        F: FnOnce(crate::bridge::SharedClient) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<(), Error>> + Send + 'static,
    {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        cx.notify();
        let rx = cx.global::<Bridge>().call(call);
        self._call = Some(
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let reply = match rx.await {
                    Ok(reply) => reply,
                    Err(_) => Err(Error::Unreachable("request cancelled".to_owned())),
                };
                let _ = this.update(cx, |this, cx| {
                    this.busy = false;
                    match reply {
                        Ok(()) => {
                            if close_editor {
                                this.editing = false;
                            }
                            this.load(cx);
                        }
                        Err(err) => this.error = Some(map_error(&err)),
                    }
                    cx.notify();
                });
            }),
        );
    }

    /// Save the editor's JSON. A parse error stays in the editor.
    pub fn save_entry(&mut self, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).text().to_owned();
        let (id, body) = match parse_editor(&text) {
            Ok(pair) => pair,
            Err(message) => {
                self.error = Some(message);
                cx.notify();
                return;
            }
        };
        let kind = self.kind.path();
        self.mutate(
            move |client| async move {
                let mut client = client.lock().await;
                client.autobrr_put(kind, &id, &body).await
            },
            true,
            cx,
        );
    }

    pub fn delete_entry(&mut self, id: &str, cx: &mut Context<Self>) {
        let kind = self.kind.path();
        let id = id.to_owned();
        self.mutate(
            move |client| async move {
                let mut client = client.lock().await;
                client.autobrr_delete(kind, &id).await
            },
            false,
            cx,
        );
    }

    /// Dry-run the filter in the editor (or the first saved filter) against
    /// the release name typed into the test field.
    pub fn test_filter(&mut self, cx: &mut Context<Self>) {
        let name = self.test_input.read(cx).text().trim().to_owned();
        if name.is_empty() {
            self.error = Some("Type a release name to test.".to_owned());
            cx.notify();
            return;
        }
        let filter = if self.editing && self.kind == ConfigKind::Filters {
            match parse_editor(self.editor.read(cx).text()) {
                Ok((_, body)) => body,
                Err(message) => {
                    self.error = Some(message);
                    cx.notify();
                    return;
                }
            }
        } else if let Some(first) = self.snapshot().and_then(|s| s.filters.first().cloned()) {
            first
        } else {
            self.error = Some("Open a filter in the editor, or save one, to test it.".to_owned());
            cx.notify();
            return;
        };
        self.error = None;
        let rx = cx.global::<Bridge>().call(move |client| async move {
            let mut client = client.lock().await;
            client.autobrr_test_filter(&filter, &name).await
        });
        self._call = Some(
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let reply = match rx.await {
                    Ok(reply) => reply,
                    Err(_) => Err(Error::Unreachable("request cancelled".to_owned())),
                };
                let _ = this.update(cx, |this, cx| {
                    match reply {
                        Ok(result) => this.test_result = Some(result),
                        Err(err) => {
                            this.test_result = None;
                            this.error = Some(map_error(&err));
                        }
                    }
                    cx.notify();
                });
            }),
        );
    }

    pub fn select_event(&mut self, id: i64, cx: &mut Context<Self>) {
        self.selected_event = Some(id);
        cx.notify();
    }
}

impl Render for AutobrrScreen {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors.clone();
        let refresh = cx.listener(|this, _: &ClickEvent, _w, cx| this.load(cx));
        let mut content = div()
            .id("autobrr-content")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap_4()
            .px_6()
            .py_4()
            .child(heading(
                "Autobrr",
                Some("IRC announces, filters, and what was grabbed or rejected."),
                &colors,
            ))
            .child(
                div().flex().flex_row().gap_2().child(
                    Button::new("autobrr-refresh")
                        .label("Refresh")
                        .icon("icons/arrow_sync.svg")
                        .appearance(ButtonAppearance::Subtle)
                        .disabled(self.snapshot.is_loading())
                        .on_click(refresh),
                ),
            );
        if let Some(message) = self.error.clone() {
            content = content.child(MessageBar::new(message).intent(MessageIntent::Error));
        }

        // Network status.
        let mut networks = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(Label::new("Networks").size(LabelSize::Subtitle));
        match self.statuses() {
            Some([]) => {
                networks = networks.child(
                    Label::new("No enabled networks. Add one under IRC networks below.")
                        .color(muted(&colors)),
                );
            }
            Some(statuses) => {
                for status in statuses {
                    let fg = if status.connected {
                        colors.status_success
                    } else {
                        muted(&colors)
                    };
                    networks = networks.child(Label::new(network_line(status)).color(fg));
                }
            }
            None => {}
        }
        content = content
            .child(networks)
            .child(self.render_config(cx))
            .child(self.render_test(cx))
            .child(self.render_feed(cx));
        div()
            .id("autobrr-screen")
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .child(content)
    }
}

impl AutobrrScreen {
    fn render_config(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors.clone();
        let radius = px(cx.theme().radii.md);
        let mut tabs = div().flex().flex_row().gap_2();
        for kind in ConfigKind::ALL {
            let click = cx.listener(move |this, _: &ClickEvent, _w, cx| this.select_kind(kind, cx));
            let appearance = if kind == self.kind {
                ButtonAppearance::Primary
            } else {
                ButtonAppearance::Subtle
            };
            tabs = tabs.child(
                Button::new(SharedString::from(format!("autobrr-tab-{}", kind.path())))
                    .label(kind.label())
                    .appearance(appearance)
                    .on_click(click),
            );
        }
        let add = cx.listener(|this, _: &ClickEvent, _w, cx| this.new_entry(cx));
        tabs = tabs.child(
            Button::new("autobrr-new")
                .label("New")
                .icon("icons/add.svg")
                .appearance(ButtonAppearance::Subtle)
                .disabled(self.busy)
                .on_click(add),
        );
        let mut section = div().flex().flex_col().gap_2().child(tabs);

        if let Some(snapshot) = self.snapshot() {
            let entries = snapshot.entries(self.kind);
            if entries.is_empty() && !self.editing {
                section = section.child(Label::new("Nothing here yet.").color(muted(&colors)));
            }
            for entry in entries {
                let (id, name) = entry_title(entry);
                let enabled = entry
                    .get("enabled")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(true);
                let edit = cx.listener({
                    let id = id.clone();
                    move |this, _: &ClickEvent, _w, cx| this.edit_entry(&id, cx)
                });
                let delete = cx.listener({
                    let id = id.clone();
                    move |this, _: &ClickEvent, _w, cx| this.delete_entry(&id, cx)
                });
                let (state, fg) = if enabled {
                    ("On", colors.status_success)
                } else {
                    ("Off", muted(&colors))
                };
                section = section.child(
                    div()
                        .id(SharedString::from(format!("autobrr-entry-{id}")))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_3()
                        .px_4()
                        .py_2()
                        .rounded(radius)
                        .bg(colors.surface_dim)
                        .border_1()
                        .border_color(colors.stroke_neutral_subtle)
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .child(Label::new(name).truncate())
                                .child(
                                    Label::new(id.clone())
                                        .size(LabelSize::Caption)
                                        .color(muted(&colors)),
                                ),
                        )
                        .child(Label::new(state).size(LabelSize::Caption).color(fg))
                        .child(
                            Button::new(SharedString::from(format!("autobrr-edit-{id}")))
                                .label("Edit")
                                .appearance(ButtonAppearance::Subtle)
                                .disabled(self.busy)
                                .on_click(edit),
                        )
                        .child(
                            Button::new(SharedString::from(format!("autobrr-delete-{id}")))
                                .label("Delete")
                                .appearance(ButtonAppearance::Subtle)
                                .disabled(self.busy)
                                .on_click(delete),
                        ),
                );
            }
        }

        if self.editing {
            let save = cx.listener(|this, _: &ClickEvent, _w, cx| this.save_entry(cx));
            let cancel = cx.listener(|this, _: &ClickEvent, _w, cx| this.cancel_edit(cx));
            section = section
                .child(
                    Label::new(
                        "Secrets show as <redacted>; leave them as they are to keep the stored value.",
                    )
                    .size(LabelSize::Caption)
                    .color(muted(&colors)),
                )
                .child(self.editor.clone())
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .child(
                            Button::new("autobrr-save")
                                .label(if self.busy { "Saving…" } else { "Save" })
                                .appearance(ButtonAppearance::Primary)
                                .disabled(self.busy)
                                .on_click(save),
                        )
                        .child(
                            Button::new("autobrr-cancel")
                                .label("Cancel")
                                .appearance(ButtonAppearance::Subtle)
                                .on_click(cancel),
                        ),
                );
        }
        section
    }

    fn render_test(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors.clone();
        let test = cx.listener(|this, _: &ClickEvent, _w, cx| this.test_filter(cx));
        let mut section = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(Label::new("Test filter").size(LabelSize::Subtitle))
            .child(
                Label::new(
                    "Dry run: tests the filter open in the editor (or the first filter) without adding anything.",
                )
                .size(LabelSize::Caption)
                .color(muted(&colors)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(div().flex_1().child(self.test_input.clone()))
                    .child(
                        Button::new("autobrr-test")
                            .label("Test")
                            .appearance(ButtonAppearance::Subtle)
                            .on_click(test),
                    ),
            );
        if let Some(result) = &self.test_result {
            let r = &result.release;
            let parsed = format!(
                "Parsed: {} · {} · {} · {} · group {} · year {}",
                r.resolution.as_deref().unwrap_or("-"),
                r.source.as_deref().unwrap_or("-"),
                r.codec.as_deref().unwrap_or("-"),
                if r.hdr.is_empty() {
                    "-".to_owned()
                } else {
                    r.hdr.join("/")
                },
                r.group.as_deref().unwrap_or("-"),
                r.year.map_or_else(|| "-".to_owned(), |y| y.to_string()),
            );
            let (verdict, fg) = if result.verdict.matched {
                (
                    format!("{} would grab this release.", result.verdict.filter_name),
                    colors.status_success,
                )
            } else {
                (
                    format!("Rejected: {}", result.verdict.reasons.join("; ")),
                    colors.status_error,
                )
            };
            section = section.child(Label::new(verdict).color(fg)).child(
                Label::new(parsed)
                    .size(LabelSize::Caption)
                    .color(muted(&colors)),
            );
        }
        section
    }

    fn render_feed(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors.clone();
        let me: Entity<Self> = cx.entity();
        let table = match self.snapshot.ready_value() {
            None if self.snapshot.is_loading() => DataTable::new()
                .id("autobrr-feed")
                .loading("Loading releases…"),
            None => DataTable::new().id("autobrr-feed").error_message(
                self.snapshot
                    .error()
                    .cloned()
                    .unwrap_or_else(|| "Autobrr is not loaded.".to_owned()),
            ),
            Some(_) => {
                let events = self.events();
                let rows = events.iter().map(|e| {
                    DataRow::new(
                        e.id.to_string(),
                        [
                            format_time(e.at),
                            status_label(&e.status).to_owned(),
                            e.release.name.clone(),
                            e.release.indexer_name.clone(),
                            e.reason(),
                        ],
                    )
                });
                let table = DataTable::new()
                    .id("autobrr-feed")
                    .columns([
                        DataColumn::new("time", "Time (UTC)").width(90.0),
                        DataColumn::new("status", "Status").width(90.0),
                        DataColumn::new("release", "Release")
                            .width(380.0)
                            .fill(true),
                        DataColumn::new("indexer", "Indexer").width(120.0),
                        DataColumn::new("reason", "Why").width(320.0),
                    ])
                    .rows(rows)
                    .empty_message("No announces yet.")
                    .max_body_height(12.0 * 32.0)
                    .on_row_select(move |id: SharedString, _window, cx| {
                        if let Ok(id) = id.parse::<i64>() {
                            me.update(cx, |screen, cx| screen.select_event(id, cx));
                        }
                    });
                match self.selected_event {
                    Some(id) => table.selected(id.to_string()),
                    None => table,
                }
            }
        };
        let mut section = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(Label::new("Release feed").size(LabelSize::Subtitle))
            .child(div().flex_none().child(table));
        let events = self.events();
        let selected = self
            .selected_event
            .and_then(|id| events.iter().find(|e| e.id == id));
        if let Some(event) = selected {
            let mut detail = div()
                .flex()
                .flex_col()
                .gap_1()
                .child(Label::new(event.release.name.clone()));
            for v in &event.verdicts {
                let line = if v.matched {
                    format!("{}: matched", v.filter_name)
                } else {
                    format!("{}: {}", v.filter_name, v.reasons.join("; "))
                };
                detail = detail.child(
                    Label::new(line)
                        .size(LabelSize::Caption)
                        .color(muted(&colors)),
                );
            }
            section = section.child(detail);
        }
        section
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_parse_and_carry_ids() {
        for kind in ConfigKind::ALL {
            let text = serde_json::to_string_pretty(&kind.template()).unwrap();
            let (id, body) = parse_editor(&text).unwrap();
            assert!(!id.is_empty());
            assert!(body.is_object());
        }
    }

    #[test]
    fn editor_refuses_bad_input() {
        assert!(parse_editor("{").unwrap_err().starts_with("Invalid JSON"));
        assert!(parse_editor("[]").is_err());
        assert!(parse_editor("{\"name\":\"x\"}").is_err());
        assert!(parse_editor("{\"id\":\"  \"}").is_err());
    }

    #[test]
    fn titles_fall_back_to_id() {
        let (id, name) = entry_title(&serde_json::json!({"id": "a"}));
        assert_eq!((id.as_str(), name.as_str()), ("a", "a"));
        let (_, name) = entry_title(&serde_json::json!({"id": "a", "name": "Alpha"}));
        assert_eq!(name, "Alpha");
    }

    #[test]
    fn time_and_status() {
        assert_eq!(format_time(3_661), "01:01:01");
        assert_eq!(format_time(86_400 + 59), "00:00:59");
        assert_eq!(status_label("grabbed"), "Grabbed");
        assert_eq!(status_label("dry_run"), "Dry run");
        assert_eq!(status_label("x"), "Unknown");
    }

    #[test]
    fn network_lines() {
        let mut s = AutobrrNetworkStatus {
            network_id: "net".into(),
            ..Default::default()
        };
        s.last_error = Some("refused".into());
        assert_eq!(network_line(&s), "net · disconnected · refused");
        s.connected = true;
        s.joined = vec!["#a".into()];
        assert_eq!(network_line(&s), "net · in #a");
    }

    #[test]
    fn merge_puts_new_events_first_without_duplicates() {
        let ev = |id| AutobrrEvent {
            id,
            ..Default::default()
        };
        let mut feed = vec![ev(2), ev(1)];
        merge_events(&mut feed, vec![ev(4), ev(3), ev(2)]);
        assert_eq!(
            feed.iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![4, 3, 2, 1]
        );
    }

    #[test]
    fn event_reasons() {
        let mut e = AutobrrEvent {
            status: "rejected".into(),
            ..Default::default()
        };
        assert_eq!(e.reason(), "no filters");
        e.verdicts = vec![rtbit_client::AutobrrVerdict {
            filter_name: "hd".into(),
            reasons: vec!["not freeleech".into(), "size unknown".into()],
            ..Default::default()
        }];
        assert_eq!(e.reason(), "hd: not freeleech, size unknown");
        e.status = "grabbed".into();
        e.filter_name = Some("hd".into());
        assert_eq!(e.reason(), "matched hd");
    }
}
