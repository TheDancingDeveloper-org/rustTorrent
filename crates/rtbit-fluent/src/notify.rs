//! Desktop notifications (WI-5547): one OS notification per torrent event.
//!
//! Events come from the difference between two polls of the torrent list, so local and remote
//! mode behave the same: [`EventDiff::observe`] takes each snapshot and returns what changed
//! since the last one. The first snapshot after a (re)connect only primes the state, so the
//! torrents that were already finished or failed when the app started are not announced.
//!
//! Sending goes through `notify-rust` (freedesktop on Linux, toast on Windows, Notification
//! Center on macOS). On Linux, clicking the notification sends the torrent's row id over a
//! channel that the lifecycle polls, which opens the window with that torrent selected.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, channel};

use rtbit_client::{Torrent, TorrentState};

use crate::app_settings::AppSettings;

/// What happened to a torrent between two polls.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EventKind {
    /// The download finished.
    Completed,
    /// The torrent went into the error state (I/O error, missing files, ...).
    Errored,
    /// A torrent appeared that the previous poll did not have: an RSS auto-download, or one
    /// added from another client or the Web UI.
    Added,
}

impl EventKind {
    /// Whether the user has this kind turned on in Settings > Desktop.
    #[must_use]
    pub fn enabled(self, settings: &AppSettings) -> bool {
        match self {
            Self::Completed => settings.notify_completed,
            Self::Errored => settings.notify_errors,
            Self::Added => settings.notify_added,
        }
    }

    fn summary(self) -> &'static str {
        match self {
            Self::Completed => "Download finished",
            Self::Errored => "Torrent error",
            Self::Added => "Torrent added",
        }
    }
}

/// One notification to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TorrentEvent {
    pub kind: EventKind,
    /// The main screen's row id: the daemon id, or the info hash.
    pub row: String,
    pub name: String,
    /// The daemon's error text, for [`EventKind::Errored`].
    pub detail: Option<String>,
}

impl TorrentEvent {
    #[must_use]
    pub fn summary(&self) -> &'static str {
        self.kind.summary()
    }

    #[must_use]
    pub fn body(&self) -> String {
        match &self.detail {
            Some(detail) if !detail.is_empty() => format!("{}\n{detail}", self.name),
            _ => self.name.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Seen {
    finished: bool,
    errored: bool,
}

fn seen(torrent: &Torrent) -> Seen {
    let stats = torrent.stats.as_ref();
    Seen {
        finished: stats.is_some_and(|s| s.finished),
        errored: stats.is_some_and(|s| s.state == Some(TorrentState::Error)),
    }
}

/// The main screen's row id for a torrent.
#[must_use]
pub fn row_id(torrent: &Torrent) -> String {
    torrent
        .id
        .map_or_else(|| torrent.info_hash.clone(), |id| id.to_string())
}

/// Remembers the last poll and turns the next one into events.
#[derive(Debug, Default)]
pub struct EventDiff {
    /// `None` until the first snapshot.
    last: Option<HashMap<String, Seen>>,
}

impl EventDiff {
    /// Forget the last poll: the next snapshot primes again. Call on a reconnect or a switch
    /// between local and remote, so a different daemon's list is not announced as new.
    pub fn reset(&mut self) {
        self.last = None;
    }

    /// Fold in a poll and return each event since the last one, once.
    pub fn observe(&mut self, torrents: &[Torrent]) -> Vec<TorrentEvent> {
        let next: HashMap<String, Seen> = torrents.iter().map(|t| (row_id(t), seen(t))).collect();
        let Some(last) = self.last.replace(next) else {
            return Vec::new();
        };
        let mut events = Vec::new();
        for torrent in torrents {
            let row = row_id(torrent);
            let now = seen(torrent);
            let name = torrent
                .name
                .clone()
                .unwrap_or_else(|| torrent.info_hash.clone());
            let event = |kind, detail| TorrentEvent {
                kind,
                row: row.clone(),
                name: name.clone(),
                detail,
            };
            match last.get(&row) {
                None => events.push(event(EventKind::Added, None)),
                Some(before) => {
                    if now.finished && !before.finished {
                        events.push(event(EventKind::Completed, None));
                    }
                    if now.errored && !before.errored {
                        let detail = torrent.stats.as_ref().and_then(|s| s.error.clone());
                        events.push(event(EventKind::Errored, detail));
                    }
                }
            }
        }
        events
    }
}

/// Sends notifications and reports clicks. Held as a gpui global by the lifecycle.
pub struct Notifier {
    pub diff: EventDiff,
    clicks_tx: Sender<String>,
    clicks: Receiver<String>,
}

impl gpui::Global for Notifier {}

impl Default for Notifier {
    fn default() -> Self {
        let (clicks_tx, clicks) = channel();
        Self {
            diff: EventDiff::default(),
            clicks_tx,
            clicks,
        }
    }
}

impl Notifier {
    /// Show the events the settings allow. Sending never blocks the UI thread.
    pub fn send(&self, events: Vec<TorrentEvent>, settings: &AppSettings) {
        for event in events.into_iter().filter(|e| e.kind.enabled(settings)) {
            show(event, self.clicks_tx.clone());
        }
    }

    /// The row of a clicked notification, if one was clicked since the last call.
    #[must_use]
    pub fn poll_click(&self) -> Option<String> {
        self.clicks.try_recv().ok()
    }
}

#[cfg(test)]
fn show(_event: TorrentEvent, _clicks: Sender<String>) {}

#[cfg(not(test))]
fn show(event: TorrentEvent, clicks: Sender<String>) {
    std::thread::spawn(move || {
        let mut note = notify_rust::Notification::new();
        note.appname(crate::WINDOW_TITLE)
            .summary(event.summary())
            .body(&event.body());
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            note.action("default", "Show");
            if let Ok(handle) = note.show() {
                handle.wait_for_action(|action| {
                    if action == "default" {
                        let _ = clicks.send(event.row.clone());
                    }
                });
            }
        }
        #[cfg(not(all(unix, not(target_os = "macos"))))]
        {
            drop(clicks);
            let _ = note.show();
        }
    });
}

#[cfg(test)]
mod tests {
    use rtbit_client::TorrentStats;

    use super::*;

    fn torrent(id: u64, finished: bool, state: TorrentState, error: Option<&str>) -> Torrent {
        Torrent {
            id: Some(id),
            info_hash: format!("hash{id}"),
            name: Some(format!("t{id}")),
            output_folder: String::new(),
            total_pieces: 0,
            category: None,
            tags: None,
            trackers: None,
            added_on: None,
            files: None,
            flags: None,
            stats: Some(TorrentStats {
                state: Some(state),
                finished,
                error: error.map(str::to_owned),
                ..Default::default()
            }),
        }
    }

    fn kinds(events: &[TorrentEvent]) -> Vec<(EventKind, &str)> {
        events.iter().map(|e| (e.kind, e.row.as_str())).collect()
    }

    #[test]
    fn first_poll_only_primes() {
        let mut diff = EventDiff::default();
        let events = diff.observe(&[
            torrent(1, true, TorrentState::Live, None),
            torrent(2, false, TorrentState::Error, Some("io")),
        ]);
        assert!(events.is_empty());
    }

    #[test]
    fn each_event_fires_exactly_once() {
        let mut diff = EventDiff::default();
        diff.observe(&[torrent(1, false, TorrentState::Live, None)]);

        let done = [torrent(1, true, TorrentState::Live, None)];
        assert_eq!(
            kinds(&diff.observe(&done)),
            vec![(EventKind::Completed, "1")]
        );
        assert!(diff.observe(&done).is_empty(), "no repeat on the next poll");

        let failed = [torrent(1, true, TorrentState::Error, Some("missing files"))];
        let events = diff.observe(&failed);
        assert_eq!(kinds(&events), vec![(EventKind::Errored, "1")]);
        assert_eq!(events[0].body(), "t1\nmissing files");
        assert!(diff.observe(&failed).is_empty());

        // Recovers, then fails again: a second occurrence, a second notification.
        diff.observe(&[torrent(1, true, TorrentState::Live, None)]);
        assert_eq!(
            kinds(&diff.observe(&failed)),
            vec![(EventKind::Errored, "1")]
        );
    }

    #[test]
    fn new_torrents_are_added_and_removed_ones_are_quiet() {
        let mut diff = EventDiff::default();
        diff.observe(&[torrent(1, false, TorrentState::Live, None)]);
        let events = diff.observe(&[
            torrent(1, false, TorrentState::Live, None),
            torrent(2, true, TorrentState::Live, None),
        ]);
        // A torrent that arrives already finished is one "added", not also "completed".
        assert_eq!(kinds(&events), vec![(EventKind::Added, "2")]);
        assert!(diff.observe(&[]).is_empty());
    }

    #[test]
    fn reset_primes_again() {
        let mut diff = EventDiff::default();
        diff.observe(&[]);
        diff.reset();
        assert!(
            diff.observe(&[torrent(5, true, TorrentState::Live, None)])
                .is_empty()
        );
    }

    #[test]
    fn settings_switch_each_kind() {
        let mut settings = AppSettings::default();
        assert!(EventKind::Completed.enabled(&settings));
        assert!(EventKind::Errored.enabled(&settings));
        assert!(!EventKind::Added.enabled(&settings));
        settings.notify_completed = false;
        assert!(!EventKind::Completed.enabled(&settings));
    }
}
