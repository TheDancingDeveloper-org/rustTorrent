//! Torrent detail pane: a bottom pane with a `TabStrip` (General, Files,
//! Peers, Trackers, HTTP sources, Pieces) for the selected torrent.
//!
//! Peers, Trackers and HTTP sources act on the selected row: a click selects
//! it, a right click selects it and runs the tab's main row action (ban the
//! peer, remove the tracker or web seed). The buttons under each table carry
//! every action.
//!
//! Every read and write runs on the bridge's tokio runtime. The pane keeps
//! the last good [`DetailSnapshot`] in an [`AsyncResource`], so a reply from a
//! superseded selection cannot overwrite the current one. The Files tab is a
//! `Tree` of folders and files. Double-clicking a node, or the checkbox and
//! priority buttons under the tree, posts the new selection and reloads.
//!
//! File priorities are skip, normal, high, and maximum. Folders summarize
//! their children and can apply a priority to every file below them.

use std::collections::{BTreeMap, HashSet};

use std::rc::Rc;

use fluent_core::{AsyncResource, ThemeProvider as _};
use fluent_layout::{
    DataColumn, DataRow, DataTable, MessageBar, MessageIntent, TabItem, TabStrip, Tree, TreeItem,
};
use fluent_primitives::{
    Button, ButtonAppearance, ButtonSize, Checkbox, CheckboxState, IconButton, Label, LabelSize,
    TextInput,
};
use gpui::{
    App, AsyncApp, ClickEvent, Context, Entity, Hsla, IntoElement, Render, SharedString, Task,
    WeakEntity, Window, canvas, div, fill, point, prelude::*, px, size,
};
use rtbit_client::{Error, TorrentFile, TorrentState, TorrentStats};
use rtbit_ui_core::{DetailSnapshot, format, map_error};

use crate::bridge::{Bridge, Poller, SharedClient};
use crate::widgets::sidebar::{muted, strip};

/// Tab ids, in strip order.
const TABS: [(&str, &str); 6] = [
    ("general", "General"),
    ("files", "Files"),
    ("peers", "Peers"),
    ("trackers", "Trackers"),
    ("web_seeds", "HTTP sources"),
    ("pieces", "Pieces"),
];

const NO_TORRENT_SELECTED: &str = "No torrent selected.";
const METADATA_RESOLVING: &str = "Torrent metadata is still resolving.";
const NO_CONNECTED_PEERS: &str = "No connected peers.";
const NO_TRACKERS: &str = "No trackers (DHT-only).";
const NO_WEB_SEEDS: &str = "No HTTP sources.";

/// The named empty state associated with each detail tab.
fn empty_state_message(tab: &str) -> &'static str {
    match tab {
        "files" | "pieces" => METADATA_RESOLVING,
        "peers" => NO_CONNECTED_PEERS,
        "trackers" => NO_TRACKERS,
        "web_seeds" => NO_WEB_SEEDS,
        _ => NO_TORRENT_SELECTED,
    }
}

/// The close-button handler the owning screen installs.
type OnClose = Rc<dyn Fn(&mut Window, &mut App)>;

/// The detail pane for one selected torrent.
pub struct DetailPane {
    torrent_id: Option<u64>,
    detail: AsyncResource<DetailSnapshot, String>,
    tabs: Entity<TabStrip>,
    tracker_input: Entity<TextInput>,
    peer_input: Entity<TextInput>,
    seed_input: Entity<TextInput>,
    /// Selected row in the Peers, Trackers and HTTP sources tables.
    selected_peer: Option<String>,
    selected_tracker: Option<String>,
    selected_seed: Option<String>,
    error: Option<String>,
    notice: Option<String>,
    /// The Files tree node the checkbox and priority buttons act on.
    selected_node: Option<SharedString>,
    /// Folder nodes the user collapsed; folders start expanded.
    collapsed: HashSet<SharedString>,
    _load: Option<Task<()>>,
    _action: Option<Task<()>>,
    _poller: Option<Poller>,
    /// The selected torrent's stats from the main screen's poll. The detail
    /// route carries no stats, so State and the Transfer group read these.
    live_stats: Option<TorrentStats>,
    /// Run by the header's close button; the owning screen hides the pane.
    on_close: Option<OnClose>,
}

fn detail_of(pane: &mut DetailPane) -> &mut AsyncResource<DetailSnapshot, String> {
    &mut pane.detail
}

/// Fetch everything the pane shows for one torrent, under one client lock.
async fn fetch_detail(client: SharedClient, id: u64) -> Result<DetailSnapshot, Error> {
    let mut client = client.lock().await;
    let torrent = client.torrent(id).await?;
    let trackers = client.trackers(id).await?;
    let peers = client.peers(id).await?;
    let pieces = client.haves(id).await?;
    // Older daemons have no web seed route; show none rather than failing.
    let web_seeds = client.web_seeds(id).await.unwrap_or_default();
    Ok(DetailSnapshot {
        torrent,
        trackers,
        peers,
        pieces,
        web_seeds,
    })
}

impl DetailPane {
    #[must_use]
    pub fn new(cx: &mut Context<Self>) -> Self {
        let tabs = cx.new(|cx| {
            let mut strip = TabStrip::new(cx);
            for (id, label) in TABS {
                strip.add_tab(TabItem::new(id).label(label));
            }
            strip
        });
        let tracker_input = cx.new(|_| TextInput::new().placeholder("Tracker URL"));
        let peer_input = cx.new(|_| TextInput::new().placeholder("ip:port, ip:port …"));
        let seed_input = cx.new(|_| TextInput::new().placeholder("HTTP source URL"));
        // A tab click notifies the strip; re-render the pane so the body follows.
        cx.observe(&tabs, |_, _, cx| cx.notify()).detach();
        Self {
            torrent_id: None,
            detail: AsyncResource::default(),
            tabs,
            tracker_input,
            peer_input,
            seed_input,
            selected_peer: None,
            selected_tracker: None,
            selected_seed: None,
            error: None,
            notice: None,
            selected_node: None,
            collapsed: HashSet::new(),
            _load: None,
            _action: None,
            _poller: None,
            live_stats: None,
            on_close: None,
        }
    }

    /// What the header's close button does (the owning screen hides the pane).
    pub fn set_on_close(&mut self, f: impl Fn(&mut Window, &mut App) + 'static) {
        self.on_close = Some(Rc::new(f));
    }

    /// The torrent the pane shows, if any.
    #[must_use]
    pub fn torrent_id(&self) -> Option<u64> {
        self.torrent_id
    }

    /// The last loaded detail, if one has arrived.
    #[must_use]
    pub fn snapshot(&self) -> Option<&DetailSnapshot> {
        self.detail.ready_value()
    }

    /// The error bar text, if the last load or file post failed.
    #[must_use]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// The active tab id.
    #[must_use]
    pub fn active_tab(&self, cx: &App) -> &'static str {
        TABS[self.tabs.read(cx).active.min(TABS.len() - 1)].0
    }

    /// Take the selected torrent's live stats from the owning screen's poll.
    pub fn set_live_stats(&mut self, stats: Option<TorrentStats>, cx: &mut Context<Self>) {
        if self.live_stats != stats {
            self.live_stats = stats;
            cx.notify();
        }
    }

    /// The stats General reads: the poll's, else any the detail route sent.
    #[must_use]
    pub fn stats(&self) -> Option<&TorrentStats> {
        self.live_stats.as_ref().or_else(|| {
            self.detail
                .ready_value()
                .and_then(|snapshot| snapshot.torrent.stats.as_ref())
        })
    }

    /// Copy the loaded torrent's info hash to the clipboard.
    pub fn copy_info_hash(&mut self, cx: &mut Context<Self>) {
        let Some(hash) = self
            .detail
            .ready_value()
            .map(|snapshot| snapshot.torrent.info_hash.clone())
        else {
            return;
        };
        cx.write_clipboard(
            gpui::ClipboardKind::Standard,
            gpui::ClipboardItem::new_string(hash),
        );
        self.notice = Some("Info hash copied.".to_owned());
        cx.notify();
    }

    /// Show torrent `id`: load its detail on the bridge. The previous detail
    /// stays until the new one lands, and superseded replies are dropped.
    pub fn select_torrent(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.torrent_id != Some(id) {
            self.selected_node = None;
            self.collapsed.clear();
            self.tracker_input
                .update(cx, |input, cx| input.set_value("", cx));
            self.peer_input
                .update(cx, |input, cx| input.set_value("", cx));
            self.seed_input
                .update(cx, |input, cx| input.set_value("", cx));
            self.selected_peer = None;
            self.selected_tracker = None;
            self.selected_seed = None;
        }
        self.torrent_id = Some(id);
        self.error = None;
        self.notice = None;
        self._load = Some(Bridge::load(self, cx, detail_of, move |client| {
            fetch_detail(client, id)
        }));
    }

    /// Clear the selection and drop any in-flight load or post.
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.torrent_id = None;
        self.live_stats = None;
        self.detail = AsyncResource::default();
        self.error = None;
        self.notice = None;
        self.selected_node = None;
        self.collapsed.clear();
        self._load = None;
        self._action = None;
        cx.notify();
    }

    /// Flip file `index` in or out of the download selection and post the
    /// whole selection to the daemon. Ignored without a loaded torrent.
    pub fn toggle_file(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(id) = self.torrent_id else {
            return;
        };
        let Some(files) = self
            .detail
            .ready_value()
            .and_then(|snapshot| snapshot.torrent.files.clone())
        else {
            return;
        };
        let Some(file) = files.get(index) else {
            return;
        };
        let included = !file.included;
        let rx = cx.global::<Bridge>().call(move |client| async move {
            let mut client = client.lock().await;
            client.set_file_included(id, index, included).await
        });
        self.await_action(id, rx, cx);
    }

    /// The selected Files tree node, if any.
    #[must_use]
    pub fn selected_node(&self) -> Option<&SharedString> {
        self.selected_node.as_ref()
    }

    /// Select a Files tree node for the checkbox and priority buttons.
    pub fn select_node(&mut self, node: SharedString, cx: &mut Context<Self>) {
        self.selected_node = Some(node);
        cx.notify();
    }

    /// Expand or collapse a folder node.
    pub fn set_expanded(&mut self, node: SharedString, expanded: bool, cx: &mut Context<Self>) {
        if expanded {
            self.collapsed.remove(&node);
        } else {
            self.collapsed.insert(node);
        }
        cx.notify();
    }

    /// Flip a tree node: a file or every file under a folder. A fully
    /// included node is skipped; anything else is included.
    pub fn toggle_node(&mut self, node: &str, cx: &mut Context<Self>) {
        let Some(files) = self.files() else {
            return;
        };
        let indices = indices_under(&files, node);
        let include = inclusion(&files, &indices) != CheckboxState::Checked;
        self.set_included(&indices, include, cx);
    }

    /// Include (priority "Normal") or skip ("Do not download") every listed
    /// file. One file posts to its own route; several post the whole new
    /// selection with `update_only_files`.
    pub fn set_included(&mut self, indices: &[usize], included: bool, cx: &mut Context<Self>) {
        let Some(id) = self.torrent_id else {
            return;
        };
        let Some(files) = self.files() else {
            return;
        };
        let indices: Vec<usize> = indices
            .iter()
            .copied()
            .filter(|&i| files.get(i).is_some_and(|f| f.included != included))
            .collect();
        match indices.as_slice() {
            [] => {}
            [index] => {
                let index = *index;
                let rx = cx.global::<Bridge>().call(move |client| async move {
                    let mut client = client.lock().await;
                    client.set_file_included(id, index, included).await
                });
                self.await_action(id, rx, cx);
            }
            _ => {
                let selection = new_selection(&files, &indices, included);
                let rx = cx.global::<Bridge>().call(move |client| async move {
                    let mut client = client.lock().await;
                    client.update_only_files(id, &selection).await
                });
                self.await_action(id, rx, cx);
            }
        }
    }

    /// Set the qbit-compatible priority for every file under a tree node.
    pub fn set_priority(&mut self, indices: &[usize], priority: u8, cx: &mut Context<Self>) {
        let Some(id) = self.torrent_id else { return };
        let Some(files) = self.files() else { return };
        let indices: Vec<usize> = indices
            .iter()
            .copied()
            .filter(|&index| files.get(index).is_some())
            .collect();
        let rx = cx.global::<Bridge>().call(move |client| async move {
            let mut client = client.lock().await;
            for index in indices {
                client.set_file_priority(id, index, priority).await?;
            }
            Ok(())
        });
        self.await_action(id, rx, cx);
    }

    /// Add the tracker URL entered in the Trackers tab and reload the detail.
    pub fn add_tracker(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.torrent_id else {
            return;
        };
        let tracker = self.tracker_input.read(cx).text().trim().to_owned();
        self.notice = None;
        if tracker.is_empty() {
            self.error = Some("Tracker URL cannot be empty.".to_owned());
            cx.notify();
            return;
        }
        let rx = cx.global::<Bridge>().call(move |client| async move {
            let mut client = client.lock().await;
            client.add_trackers(id, &[tracker]).await
        });
        self._action = Some(
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let reply = match rx.await {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(err)) => Err(map_error(&err)),
                    Err(_) => Err("request cancelled".to_owned()),
                };
                let _ = this.update(cx, |this, cx| this.finish_add_tracker(id, reply, cx));
            }),
        );
    }

    /// Select a row in the Peers (`peer`), Trackers (`tracker`) or HTTP
    /// sources (`seed`) table.
    pub fn select_row(&mut self, table: &str, id: String, cx: &mut Context<Self>) {
        match table {
            "peer" => self.selected_peer = Some(id),
            "tracker" => {
                self.tracker_input
                    .update(cx, |input, cx| input.set_value(id.clone(), cx));
                self.selected_tracker = Some(id);
            }
            "seed" => {
                self.seed_input
                    .update(cx, |input, cx| input.set_value(id.clone(), cx));
                self.selected_seed = Some(id);
            }
            _ => {}
        }
        cx.notify();
    }

    /// The selected peer row's address, if any.
    #[must_use]
    pub fn selected_peer(&self) -> Option<&str> {
        self.selected_peer.as_deref()
    }

    /// Copy the selected peer's `ip:port` to the clipboard.
    pub fn copy_peer_address(&mut self, cx: &mut Context<Self>) {
        let Some(addr) = self.selected_peer.clone() else {
            self.error = Some("Select a peer first.".to_owned());
            cx.notify();
            return;
        };
        cx.write_clipboard(
            gpui::ClipboardKind::Standard,
            gpui::ClipboardItem::new_string(addr),
        );
        self.notice = Some("Peer address copied.".to_owned());
        cx.notify();
    }

    /// Ban the selected peer's IP. The daemon drops its connections and
    /// keeps the ban across restarts.
    pub fn ban_selected_peer(&mut self, cx: &mut Context<Self>) {
        let (Some(id), Some(addr)) = (self.torrent_id, self.selected_peer.clone()) else {
            self.error = Some("Select a peer first.".to_owned());
            cx.notify();
            return;
        };
        self.selected_peer = None;
        let rx = cx.global::<Bridge>().call(move |client| async move {
            let mut client = client.lock().await;
            client.ban_peers(&[addr]).await
        });
        self.await_action_notice(id, rx, "Peer banned.", cx);
    }

    /// Add the peers typed in the Peers tab (`ip:port`, comma or space separated).
    pub fn add_peers(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.torrent_id else { return };
        let text = self.peer_input.read(cx).text().to_owned();
        let peers = match parse_peer_list(&text) {
            Ok(peers) => peers,
            Err(message) => {
                self.error = Some(message);
                cx.notify();
                return;
            }
        };
        self.peer_input
            .update(cx, |input, cx| input.set_value("", cx));
        let rx = cx.global::<Bridge>().call(move |client| async move {
            let mut client = client.lock().await;
            client.add_peers(id, &peers).await
        });
        self.await_action_notice(id, rx, "Peers added.", cx);
    }

    /// Replace the selected tracker with the URL in the tracker field.
    pub fn edit_tracker(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.torrent_id else { return };
        let Some(orig) = self.selected_tracker.clone() else {
            self.error = Some("Select a tracker first.".to_owned());
            cx.notify();
            return;
        };
        let new = self.tracker_input.read(cx).text().trim().to_owned();
        if new.is_empty() || new == orig {
            self.error = Some("Enter the new tracker URL.".to_owned());
            cx.notify();
            return;
        }
        self.selected_tracker = Some(new.clone());
        let rx = cx.global::<Bridge>().call(move |client| async move {
            let mut client = client.lock().await;
            client.edit_tracker(id, &orig, &new).await
        });
        self.await_action_notice(id, rx, "Tracker updated.", cx);
    }

    /// Remove the selected tracker.
    pub fn remove_tracker(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.torrent_id else { return };
        let Some(url) = self.selected_tracker.take() else {
            self.error = Some("Select a tracker first.".to_owned());
            cx.notify();
            return;
        };
        self.tracker_input
            .update(cx, |input, cx| input.set_value("", cx));
        let rx = cx.global::<Bridge>().call(move |client| async move {
            let mut client = client.lock().await;
            client.remove_trackers(id, &[url]).await
        });
        self.await_action_notice(id, rx, "Tracker removed.", cx);
    }

    /// Add the URL in the HTTP sources field as a web seed.
    pub fn add_web_seed(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.torrent_id else { return };
        let url = self.seed_input.read(cx).text().trim().to_owned();
        if url.is_empty() {
            self.error = Some("HTTP source URL cannot be empty.".to_owned());
            cx.notify();
            return;
        }
        self.seed_input
            .update(cx, |input, cx| input.set_value("", cx));
        self.selected_seed = None;
        let rx = cx.global::<Bridge>().call(move |client| async move {
            let mut client = client.lock().await;
            client.add_web_seeds(id, &[url]).await
        });
        self.await_action_notice(id, rx, "HTTP source added.", cx);
    }

    /// Replace the selected web seed with the URL in the field.
    pub fn edit_web_seed(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.torrent_id else { return };
        let Some(orig) = self.selected_seed.clone() else {
            self.error = Some("Select an HTTP source first.".to_owned());
            cx.notify();
            return;
        };
        let new = self.seed_input.read(cx).text().trim().to_owned();
        if new.is_empty() || new == orig {
            self.error = Some("Enter the new HTTP source URL.".to_owned());
            cx.notify();
            return;
        }
        self.selected_seed = Some(new.clone());
        let rx = cx.global::<Bridge>().call(move |client| async move {
            let mut client = client.lock().await;
            client.edit_web_seed(id, &orig, &new).await
        });
        self.await_action_notice(id, rx, "HTTP source updated.", cx);
    }

    /// Remove the selected web seed.
    pub fn remove_web_seed(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.torrent_id else { return };
        let Some(url) = self.selected_seed.take() else {
            self.error = Some("Select an HTTP source first.".to_owned());
            cx.notify();
            return;
        };
        self.seed_input
            .update(cx, |input, cx| input.set_value("", cx));
        let rx = cx.global::<Bridge>().call(move |client| async move {
            let mut client = client.lock().await;
            client.remove_web_seeds(id, &[url]).await
        });
        self.await_action_notice(id, rx, "HTTP source removed.", cx);
    }

    /// Like `await_action`, then show `notice` once the reload starts.
    fn await_action_notice(
        &mut self,
        id: u64,
        rx: tokio::sync::oneshot::Receiver<Result<(), Error>>,
        notice: &'static str,
        cx: &mut Context<Self>,
    ) {
        self.error = None;
        self.notice = None;
        self._action = Some(
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let reply = match rx.await {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(err)) => Err(map_error(&err)),
                    Err(_) => Err("request cancelled".to_owned()),
                };
                let _ = this.update(cx, |this, cx| {
                    let ok = reply.is_ok();
                    this.finish_action(id, reply, cx);
                    if ok && this.torrent_id == Some(id) {
                        this.notice = Some(notice.to_owned());
                    }
                });
            }),
        );
    }

    fn files(&self) -> Option<Vec<TorrentFile>> {
        self.detail
            .ready_value()
            .and_then(|snapshot| snapshot.torrent.files.clone())
    }

    fn await_action(
        &mut self,
        id: u64,
        rx: tokio::sync::oneshot::Receiver<Result<(), Error>>,
        cx: &mut Context<Self>,
    ) {
        self._action = Some(
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let reply = match rx.await {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(err)) => Err(map_error(&err)),
                    Err(_) => Err("request cancelled".to_owned()),
                };
                let _ = this.update(cx, |this, cx| this.finish_action(id, reply, cx));
            }),
        );
    }

    fn finish_action(&mut self, id: u64, reply: Result<(), String>, cx: &mut Context<Self>) {
        match reply {
            // Reload so the checkboxes show what the daemon now holds.
            Ok(()) if self.torrent_id == Some(id) => self.select_torrent(id, cx),
            Ok(()) => {}
            Err(message) => self.error = Some(message),
        }
        cx.notify();
    }

    fn finish_add_tracker(&mut self, id: u64, reply: Result<(), String>, cx: &mut Context<Self>) {
        match reply {
            Ok(()) if self.torrent_id == Some(id) => {
                self.tracker_input
                    .update(cx, |input, cx| input.set_value("", cx));
                self.select_torrent(id, cx);
                self.notice = Some("Tracker added.".to_owned());
            }
            Ok(()) => {}
            Err(message) => {
                self.notice = None;
                self.error = Some(message);
            }
        }
        cx.notify();
    }

    fn body(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Some(snapshot) = self.detail.ready_value() else {
            let text = if self.torrent_id.is_some() {
                "Loading…"
            } else {
                NO_TORRENT_SELECTED
            };
            return empty(text, cx).into_any_element();
        };
        match self.active_tab(cx) {
            "files" if snapshot.torrent.files.is_none() => {
                empty(empty_state_message("files"), cx).into_any_element()
            }
            "files" => files(snapshot, self, cx).into_any_element(),
            "peers" => peers_table(snapshot, self, cx).into_any_element(),
            "trackers" => trackers_table(snapshot, self, cx).into_any_element(),
            "web_seeds" => web_seeds_table(snapshot, self, cx).into_any_element(),
            "pieces" if snapshot.pieces.have.is_empty() => {
                empty(empty_state_message("pieces"), cx).into_any_element()
            }
            "pieces" => pieces_summary(snapshot, cx).into_any_element(),
            _ => general(snapshot, self.stats(), cx).into_any_element(),
        }
    }
}

/// Tree node id of a folder (its path joined with `/`).
fn dir_id(path: &str) -> SharedString {
    format!("dir:{path}").into()
}

/// Tree node id of file `index`.
fn file_id(index: usize) -> SharedString {
    format!("file:{index}").into()
}

/// A file's path parts. Older daemons send no `components`; split the name.
fn parts(file: &TorrentFile) -> Vec<&str> {
    if file.components.is_empty() {
        file.name.split('/').filter(|p| !p.is_empty()).collect()
    } else {
        file.components.iter().map(String::as_str).collect()
    }
}

/// Indices of the files a node covers: one for a file, every file below for a folder.
fn indices_under(files: &[TorrentFile], node: &str) -> Vec<usize> {
    if let Some(index) = node.strip_prefix("file:") {
        return index
            .parse()
            .ok()
            .filter(|i| *i < files.len())
            .into_iter()
            .collect();
    }
    let Some(dir) = node.strip_prefix("dir:") else {
        return Vec::new();
    };
    let prefix: Vec<&str> = dir.split('/').collect();
    files
        .iter()
        .enumerate()
        .filter(|(_, file)| {
            let parts = parts(file);
            parts.len() > prefix.len() && parts[..prefix.len()] == prefix[..]
        })
        .map(|(i, _)| i)
        .collect()
}

/// Checkbox state of a set of files: all in, none in, or a mix.
fn inclusion(files: &[TorrentFile], indices: &[usize]) -> CheckboxState {
    let included = indices.iter().filter(|&&i| files[i].included).count();
    match included {
        0 => CheckboxState::Unchecked,
        n if n == indices.len() => CheckboxState::Checked,
        _ => CheckboxState::Indeterminate,
    }
}

/// The priority a checkbox state stands for.
fn priority_label(priority: u8) -> &'static str {
    match priority {
        0 => "Do not download",
        1 => "Normal",
        6 => "High",
        7 => "Maximum",
        _ => "Mixed",
    }
}

fn effective_priority(file: &TorrentFile) -> u8 {
    if !file.included && file.priority == 1 {
        0
    } else {
        file.priority
    }
}

fn node_priority(files: &[TorrentFile], indices: &[usize]) -> Option<u8> {
    let first = effective_priority(files.get(*indices.first()?)?);
    indices
        .iter()
        .all(|&index| {
            files
                .get(index)
                .is_some_and(|file| effective_priority(file) == first)
        })
        .then_some(first)
}

/// The whole selection after setting `changed` to `included`.
fn new_selection(files: &[TorrentFile], changed: &[usize], included: bool) -> Vec<usize> {
    files
        .iter()
        .enumerate()
        .filter(|(i, file)| {
            if changed.contains(i) {
                included
            } else {
                file.included
            }
        })
        .map(|(i, _)| i)
        .collect()
}

/// Folder and file nodes, folders first and sorted by name, files in torrent order.
fn file_tree(files: &[TorrentFile], collapsed: &HashSet<SharedString>) -> Vec<TreeItem> {
    let all: Vec<usize> = (0..files.len()).collect();
    level(files, &all, &[], collapsed)
}

fn level(
    files: &[TorrentFile],
    indices: &[usize],
    prefix: &[&str],
    collapsed: &HashSet<SharedString>,
) -> Vec<TreeItem> {
    let mut dirs: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    let mut leaves = Vec::new();
    for &i in indices {
        let parts = parts(&files[i]);
        match parts.get(prefix.len()) {
            Some(name) if parts.len() > prefix.len() + 1 => dirs.entry(name).or_default().push(i),
            _ => leaves.push(i),
        }
    }
    let mut items = Vec::new();
    for (name, under) in dirs {
        let mut path = prefix.to_vec();
        path.push(name);
        let id = dir_id(&path.join("/"));
        let size: u64 = under.iter().map(|&i| files[i].length).sum();
        let badge = format!(
            "{}  {}",
            format::bytes(size),
            priority_label(node_priority(files, &under).unwrap_or(255))
        );
        let mut item = TreeItem::new(id.clone(), name.to_owned())
            .badge(badge)
            .expanded(!collapsed.contains(&id));
        item.children = level(files, &under, &path, collapsed);
        items.push(item);
    }
    for i in leaves {
        let file = &files[i];
        let name = parts(file)
            .last()
            .map_or(file.name.as_str(), |n| n)
            .to_owned();
        let badge = format!(
            "{}  {}",
            format::bytes(file.length),
            priority_label(effective_priority(file))
        );
        items.push(TreeItem::new(file_id(i), name).badge(badge));
    }
    items
}

/// The file tree, then the selected node's checkbox and priority buttons.
/// Double-clicking a node flips it as the checkbox would.
fn files(
    snapshot: &DetailSnapshot,
    pane: &DetailPane,
    cx: &mut Context<DetailPane>,
) -> impl IntoElement {
    let me = cx.entity();
    let list = snapshot.torrent.files.as_deref().unwrap_or_default();
    let mut tree = Tree::new()
        .items(file_tree(list, &pane.collapsed))
        .on_select({
            let me = me.clone();
            move |node, _, _, cx| me.update(cx, |pane, cx| pane.select_node(node, cx))
        })
        .on_toggle({
            let me = me.clone();
            move |node, expanded, _, _, cx| {
                me.update(cx, |pane, cx| pane.set_expanded(node, expanded, cx));
            }
        })
        .on_activate({
            let me = me.clone();
            move |node, _, _, cx| me.update(cx, |pane, cx| pane.toggle_node(&node, cx))
        });
    if let Some(node) = &pane.selected_node {
        tree = tree.selected(node.clone());
    }
    let mut column = div().flex().flex_col().gap_2().child(tree);
    let selected = pane
        .selected_node
        .as_ref()
        .map(|node| (node.clone(), indices_under(list, node)))
        .filter(|(_, indices)| !indices.is_empty());
    if let Some((node, indices)) = selected {
        let state = inclusion(list, &indices);
        let priority_button = |id: &'static str, label: &'static str, priority: u8| {
            let me = me.clone();
            let indices = indices.clone();
            Button::new(id).label(label).on_click(
                move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    me.update(cx, |pane, cx| pane.set_priority(&indices, priority, cx));
                },
            )
        };
        let toggle = {
            let me = me.clone();
            Checkbox::new("torrent-file-node")
                .state(state)
                .on_click(move |_, _, _, cx| me.update(cx, |pane, cx| pane.toggle_node(&node, cx)))
        };
        column = column.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(toggle)
                .child(Label::new(format!(
                    "Priority: {}",
                    node_priority(list, &indices)
                        .map(priority_label)
                        .unwrap_or("Mixed")
                )))
                .child(priority_button("torrent-file-normal", "Normal", 1))
                .child(priority_button("torrent-file-high", "High", 6))
                .child(priority_button("torrent-file-maximum", "Maximum", 7))
                .child(priority_button("torrent-file-skip", "Do not download", 0)),
        );
    }
    column
}

/// A muted, centred empty-state line.
fn empty(text: &'static str, cx: &App) -> impl IntoElement {
    div()
        .flex()
        .flex_1()
        .items_center()
        .justify_center()
        .py_6()
        .child(Label::new(text).color(muted(&cx.theme().colors)))
}

/// The piece bar's numbers: how many pieces are held out of the total.
fn pieces_text(snapshot: &DetailSnapshot) -> String {
    let have = snapshot.pieces.have.iter().filter(|h| **h).count();
    let total = snapshot.pieces.have.len();
    let percent = if total == 0 {
        0.0
    } else {
        have as f64 * 100.0 / total as f64
    };
    format!("Pieces held: {have} of {total} ({percent:.1}%)")
}

/// Fold the piece map into `buckets` cells, each the share of its pieces that are held.
fn piece_buckets(have: &[bool], buckets: usize) -> Vec<f32> {
    if have.is_empty() || buckets == 0 {
        return Vec::new();
    }
    let buckets = buckets.min(have.len());
    (0..buckets)
        .map(|b| {
            let start = b * have.len() / buckets;
            let end = ((b + 1) * have.len() / buckets).max(start + 1);
            let held = have[start..end].iter().filter(|h| **h).count();
            held as f32 / (end - start) as f32
        })
        .collect()
}

/// The Pieces tab: a segmented availability bar across the pane, then the summary.
fn pieces_summary(snapshot: &DetailSnapshot, cx: &App) -> impl IntoElement {
    let colors = &cx.theme().colors;
    let held: Hsla = colors.accent;
    let missing: Hsla = colors.subtle_selected;
    let have = snapshot.pieces.have.clone();
    let bar = canvas(
        |_, _, _| {},
        move |bounds, (), window, _| {
            // One cell per 3 px keeps a 100k-piece torrent cheap to paint.
            let cells = piece_buckets(&have, (f32::from(bounds.size.width) / 3.0) as usize);
            if cells.is_empty() {
                return;
            }
            window.paint_quad(fill(bounds, missing));
            let width = f32::from(bounds.size.width) / cells.len() as f32;
            for (index, share) in cells.iter().enumerate() {
                if *share <= 0.0 {
                    continue;
                }
                let origin = point(bounds.origin.x + px(width * index as f32), bounds.origin.y);
                let cell = gpui::Bounds::new(origin, size(px(width.ceil()), bounds.size.height));
                window.paint_quad(fill(cell, held.opacity(0.35 + 0.65 * share)));
            }
        },
    )
    .w_full()
    .h(px(18.0));
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .id("piece-bar")
                .w_full()
                .rounded(px(cx.theme().radii.sm))
                .overflow_hidden()
                .border_1()
                .border_color(colors.stroke_neutral_subtle)
                .child(bar),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .gap_4()
                .child(Label::new(pieces_text(snapshot)))
                .child(legend("Held", held, cx))
                .child(legend("Missing", missing, cx)),
        )
}

fn legend(text: &'static str, color: Hsla, cx: &App) -> impl IntoElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .child(div().size(px(10.0)).rounded(px(2.0)).bg(color))
        .child(
            Label::new(text)
                .size(LabelSize::Caption)
                .color(muted(&cx.theme().colors)),
        )
}

/// The detail view's state word: Downloading or Seeding for a live
/// torrent, else the grid's label (Paused, Error, Checking, Files missing).
fn detail_state_label(stats: Option<&TorrentStats>) -> String {
    let Some(stats) = stats else {
        return format::row_state_label(None);
    };
    if format::is_missing_files(Some(stats)) {
        return format::row_state_label(Some(stats));
    }
    match stats.state {
        Some(TorrentState::Live) if stats.finished => "Seeding".to_owned(),
        Some(TorrentState::Live) => "Downloading".to_owned(),
        Some(TorrentState::Paused) => "Paused".to_owned(),
        Some(TorrentState::Error) => "Error".to_owned(),
        Some(TorrentState::Initializing) => format::row_state_label(Some(stats)),
        _ => format::row_state_label(Some(stats)),
    }
}

/// Uploaded over downloaded, two decimals; `∞` when only uploading.
fn share_ratio(uploaded: u64, downloaded: u64) -> String {
    match (uploaded, downloaded) {
        (0, 0) => "0.00".to_owned(),
        (_, 0) => "∞".to_owned(),
        _ => format!("{:.2}", uploaded as f64 / downloaded as f64),
    }
}

/// Progress as `42.0% (4.2 KiB / 10.0 KiB)`.
fn progress_text(done: u64, total: u64) -> String {
    if total == 0 {
        return format::bytes(done);
    }
    let percent = done.min(total) as f64 * 100.0 / total as f64;
    format!("{percent:.1}% ({})", format::progress(done, total))
}

/// The General tab's Transfer group, in display order.
fn transfer_fields(
    snapshot: &DetailSnapshot,
    stats: Option<&TorrentStats>,
) -> Vec<(&'static str, String)> {
    let dash = || "—".to_owned();
    let live = stats.and_then(|stats| stats.live.as_ref());
    let mut fields = vec![("State", detail_state_label(stats))];
    if let Some(error) = stats
        .filter(|stats| {
            format::is_missing_files(Some(stats)) || stats.state == Some(TorrentState::Error)
        })
        .and_then(|stats| stats.error.as_ref())
    {
        fields.push(("Error", error.clone()));
    }
    let Some(stats) = stats else {
        for key in [
            "Progress",
            "Downloaded",
            "Uploaded",
            "Share ratio",
            "Download speed",
            "Upload speed",
            "ETA",
        ] {
            fields.push((key, dash()));
        }
        fields.push(("Peers", snapshot.peers.peers.len().to_string()));
        return fields;
    };
    fields.push((
        "Progress",
        progress_text(stats.progress_bytes, stats.total_bytes),
    ));
    fields.push(("Downloaded", format::bytes(stats.progress_bytes)));
    fields.push(("Uploaded", format::bytes(stats.uploaded_bytes)));
    fields.push((
        "Share ratio",
        share_ratio(stats.uploaded_bytes, stats.progress_bytes),
    ));
    fields.push((
        "Download speed",
        live.map_or_else(dash, |live| format::speed(&live.download_speed)),
    ));
    fields.push((
        "Upload speed",
        live.map_or_else(dash, |live| format::speed(&live.upload_speed)),
    ));
    let eta = if stats.finished {
        dash()
    } else {
        live.and_then(|live| live.time_remaining.as_ref())
            .map(|eta| eta.human_readable.clone())
            .filter(|eta| !eta.is_empty())
            .unwrap_or_else(|| {
                if live.is_some() {
                    "∞".to_owned()
                } else {
                    dash()
                }
            })
    };
    fields.push(("ETA", eta));
    let connected = snapshot.peers.peers.len();
    let peers = match live.and_then(|live| live.snapshot.as_ref()) {
        Some(counts) => format!(
            "{} seeds, {} peers ({connected} connected)",
            counts.connected_seeders, counts.connected_leechers
        ),
        None => format!("{connected} connected"),
    };
    fields.push(("Peers", peers));
    fields
}

/// The General tab's Information group, in display order.
fn information_fields(
    snapshot: &DetailSnapshot,
    stats: Option<&TorrentStats>,
) -> Vec<(&'static str, String)> {
    let torrent = &snapshot.torrent;
    let have = snapshot.pieces.have.iter().filter(|h| **h).count() as u64;
    let total_size = stats
        .map(|stats| stats.total_bytes)
        .filter(|total| *total > 0)
        .or_else(|| {
            torrent
                .files
                .as_ref()
                .map(|files| files.iter().map(|file| file.length).sum())
        });
    let tags = torrent
        .tags
        .as_ref()
        .filter(|tags| !tags.is_empty())
        .map(|tags| tags.join(", "));
    vec![
        ("Name", torrent.name.clone().unwrap_or_default()),
        ("Info hash", torrent.info_hash.clone()),
        ("Save path", torrent.output_folder.clone()),
        (
            "Total size",
            total_size.map_or_else(|| "—".to_owned(), format::bytes),
        ),
        ("Pieces", piece_count_text(have, torrent.total_pieces)),
        (
            "Category",
            torrent
                .category
                .clone()
                .filter(|c| !c.is_empty())
                .unwrap_or_else(|| "—".to_owned()),
        ),
        ("Tags", tags.unwrap_or_else(|| "—".to_owned())),
    ]
}

/// Pieces held out of the total as plain counts, e.g. `1 / 10 (10.0%)`.
fn piece_count_text(have: u64, total: u32) -> String {
    if total == 0 {
        return "0 / 0".to_owned();
    }
    let percent = have as f64 * 100.0 / f64::from(total);
    format!("{have} / {total} ({percent:.1}%)")
}

/// Font for values, so digits line up in columns.
const VALUE_FONT: &str = "Cascadia Mono";

/// One captioned group of the General tab: a heading, then caption/value rows.
fn general_group(
    heading: &'static str,
    fields: Vec<(&'static str, String)>,
    on_copy: Option<gpui::AnyElement>,
    cx: &App,
) -> gpui::Div {
    let colors = &cx.theme().colors;
    let mut group = div()
        .flex()
        .flex_col()
        .gap_1()
        .flex_1()
        .min_w(px(260.0))
        .child(
            div()
                .pb_1()
                .child(Label::new(heading).size(LabelSize::Subtitle)),
        );
    let mut on_copy = on_copy;
    for (key, value) in fields {
        let value_label = if key == "Error" {
            Label::new(value).color(colors.status_error)
        } else {
            Label::new(value)
        };
        let mut value_cell = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .flex_1()
            .min_w_0()
            .font_family(VALUE_FONT)
            .child(value_label);
        if key == "Info hash"
            && let Some(button) = on_copy.take()
        {
            value_cell = value_cell.child(button);
        }
        group = group.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_3()
                .min_h(px(22.0))
                .child(
                    div().w(px(110.0)).flex_none().child(
                        Label::new(key)
                            .size(LabelSize::Caption)
                            .color(muted(colors)),
                    ),
                )
                .child(value_cell),
        );
    }
    group
}

/// The General tab: Transfer and Information side by side.
fn general(
    snapshot: &DetailSnapshot,
    stats: Option<&TorrentStats>,
    cx: &mut Context<DetailPane>,
) -> impl IntoElement {
    let copy = Button::new("detail-copy-hash")
        .label("Copy")
        .appearance(ButtonAppearance::Subtle)
        .size(ButtonSize::Small)
        .on_click(cx.listener(|pane, _: &ClickEvent, _, cx| pane.copy_info_hash(cx)))
        .into_any_element();
    div()
        .id("detail-general")
        .flex()
        .flex_row()
        .flex_wrap()
        .items_start()
        .gap_6()
        .child(general_group(
            "Transfer",
            transfer_fields(snapshot, stats),
            None,
            cx,
        ))
        .child(general_group(
            "Information",
            information_fields(snapshot, stats),
            Some(copy),
            cx,
        ))
}

/// Parse a list of `ip:port` peers separated by commas, spaces or newlines.
fn parse_peer_list(text: &str) -> Result<Vec<String>, String> {
    let peers: Vec<String> = text
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect();
    if peers.is_empty() {
        return Err("Enter at least one peer as ip:port.".to_owned());
    }
    if let Some(bad) = peers
        .iter()
        .find(|p| p.parse::<std::net::SocketAddr>().is_err())
    {
        return Err(format!("Not an ip:port address: {bad}"));
    }
    Ok(peers)
}

fn per_second(bps: u64) -> String {
    if bps == 0 {
        String::new()
    } else {
        format!("{}/s", format::bytes(bps))
    }
}

/// One row per connected peer: address, client, flags, progress, speeds and totals.
fn peer_rows(snapshot: &DetailSnapshot) -> Vec<[String; 8]> {
    snapshot
        .peers
        .peers
        .iter()
        .map(|peer| {
            [
                peer.addr.clone(),
                peer.client.clone(),
                peer.flags.clone(),
                format!("{:.1}%", peer.progress * 100.0),
                per_second(peer.download_speed),
                per_second(peer.upload_speed),
                format::bytes(peer.fetched_bytes),
                format::bytes(peer.uploaded_bytes),
            ]
        })
        .collect()
}

/// A row of small action buttons under a table.
fn action_button(
    id: &'static str,
    label: &'static str,
    cx: &mut Context<DetailPane>,
    f: impl Fn(&mut DetailPane, &mut Context<DetailPane>) + 'static,
) -> Button {
    Button::new(id)
        .label(label)
        .appearance(ButtonAppearance::Subtle)
        .size(ButtonSize::Small)
        .on_click(cx.listener(move |pane, _: &ClickEvent, _, cx| f(pane, cx)))
}

fn peers_table(
    snapshot: &DetailSnapshot,
    pane: &DetailPane,
    cx: &mut Context<DetailPane>,
) -> impl IntoElement {
    let rows = peer_rows(snapshot)
        .into_iter()
        .map(|cells| DataRow::new(cells[0].clone(), cells));
    let me = cx.entity().downgrade();
    let menu_me = me.clone();
    let mut table = DataTable::new()
        .id("detail-peers-table")
        .columns([
            DataColumn::new("addr", "Address").width(180.0).fill(true),
            DataColumn::new("client", "Client").width(140.0),
            DataColumn::new("flags", "Flags").width(70.0),
            DataColumn::new("progress", "Progress").width(70.0),
            DataColumn::new("dl", "Down speed").width(90.0),
            DataColumn::new("ul", "Up speed").width(90.0),
            DataColumn::new("down", "Downloaded").width(90.0),
            DataColumn::new("up", "Uploaded").width(90.0),
        ])
        .rows(rows)
        .max_body_height(150.0)
        .empty_message(empty_state_message("peers"))
        .on_row_click(move |id: SharedString, _, _, app| {
            let _ = me.update(app, |pane, cx| pane.select_row("peer", id.to_string(), cx));
        })
        // Right click: select the peer and copy its address.
        .on_row_context_menu(move |id: SharedString, _, _, app| {
            let _ = menu_me.update(app, |pane, cx| {
                pane.select_row("peer", id.to_string(), cx);
                pane.copy_peer_address(cx);
            });
        });
    if let Some(selected) = pane.selected_peer.clone() {
        table = table.selected(selected);
    }
    div().flex().flex_col().gap_2().child(table).child(
        div()
            .flex()
            .gap_2()
            .items_center()
            .child(action_button("peer-ban", "Ban peer", cx, |p, cx| {
                p.ban_selected_peer(cx)
            }))
            .child(action_button("peer-copy", "Copy address", cx, |p, cx| {
                p.copy_peer_address(cx)
            }))
            .child(div().flex_1().child(pane.peer_input.clone()))
            .child(action_button("peer-add", "Add peers", cx, |p, cx| {
                p.add_peers(cx)
            })),
    )
}

/// One row per tracker: url, state, seeders, leechers.
fn tracker_rows(snapshot: &DetailSnapshot) -> Vec<[String; 4]> {
    snapshot
        .trackers
        .trackers
        .iter()
        .map(|tracker| {
            [
                tracker.url.clone(),
                format!("{:?}", tracker.state),
                tracker.seeders.map_or_else(String::new, |n| n.to_string()),
                tracker.leechers.map_or_else(String::new, |n| n.to_string()),
            ]
        })
        .collect()
}

fn trackers_table(
    snapshot: &DetailSnapshot,
    pane: &DetailPane,
    cx: &mut Context<DetailPane>,
) -> impl IntoElement {
    let rows = tracker_rows(snapshot)
        .into_iter()
        .map(|cells| DataRow::new(cells[0].clone(), cells));
    let add = cx.listener(|this, _: &ClickEvent, _window, cx| this.add_tracker(cx));
    let me = cx.entity().downgrade();
    let mut table = DataTable::new()
        .id("detail-trackers-table")
        .columns([
            DataColumn::new("url", "Tracker").width(260.0).fill(true),
            DataColumn::new("state", "State").width(90.0),
            DataColumn::new("seeders", "Seeders").width(80.0),
            DataColumn::new("leechers", "Leechers").width(80.0),
        ])
        .rows(rows)
        .max_body_height(170.0)
        .empty_message(empty_state_message("trackers"))
        .on_row_click(move |id: SharedString, _, _, app| {
            let _ = me.update(app, |pane, cx| {
                pane.select_row("tracker", id.to_string(), cx)
            });
        });
    if let Some(selected) = pane.selected_tracker.clone() {
        table = table.selected(selected);
    }
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .flex()
                .gap_2()
                .child(div().flex_1().child(pane.tracker_input.clone()))
                .child(
                    Button::new("add-tracker")
                        .label("Add")
                        .appearance(ButtonAppearance::Accent)
                        .on_click(add),
                )
                .child(action_button(
                    "edit-tracker",
                    "Replace selected",
                    cx,
                    |p, cx| p.edit_tracker(cx),
                ))
                .child(action_button(
                    "remove-tracker",
                    "Remove selected",
                    cx,
                    |p, cx| p.remove_tracker(cx),
                )),
        )
        .child(table)
}

fn web_seeds_table(
    snapshot: &DetailSnapshot,
    pane: &DetailPane,
    cx: &mut Context<DetailPane>,
) -> impl IntoElement {
    let rows = snapshot
        .web_seeds
        .iter()
        .map(|url| DataRow::new(url.clone(), [url.clone()]));
    let me = cx.entity().downgrade();
    let mut table = DataTable::new()
        .id("detail-web-seeds-table")
        .columns([DataColumn::new("url", "URL").width(360.0).fill(true)])
        .rows(rows)
        .max_body_height(170.0)
        .empty_message(empty_state_message("web_seeds"))
        .on_row_click(move |id: SharedString, _, _, app| {
            let _ = me.update(app, |pane, cx| pane.select_row("seed", id.to_string(), cx));
        });
    if let Some(selected) = pane.selected_seed.clone() {
        table = table.selected(selected);
    }
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .flex()
                .gap_2()
                .child(div().flex_1().child(pane.seed_input.clone()))
                .child(
                    Button::new("add-web-seed")
                        .label("Add")
                        .appearance(ButtonAppearance::Accent)
                        .on_click(cx.listener(|p, _: &ClickEvent, _, cx| p.add_web_seed(cx))),
                )
                .child(action_button(
                    "edit-web-seed",
                    "Replace selected",
                    cx,
                    |p, cx| p.edit_web_seed(cx),
                ))
                .child(action_button(
                    "remove-web-seed",
                    "Remove selected",
                    cx,
                    |p, cx| p.remove_web_seed(cx),
                )),
        )
        .child(table)
}

impl Render for DetailPane {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors.clone();
        let mut header = strip("detail-header", &colors)
            .h(px(40.0))
            .child(div().flex_1().min_w_0().child(self.tabs.clone()));
        if let Some(on_close) = self.on_close.clone() {
            header = header.child(
                IconButton::new("detail-close", "icons/dismiss.svg")
                    .label("Close details")
                    .appearance(ButtonAppearance::Subtle)
                    .size(ButtonSize::Small)
                    .on_click(move |_, window, cx| on_close(window, cx)),
            );
        }
        let mut body = div()
            .id("detail-body")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap_2()
            .p_3();
        if let Some(message) = &self.error {
            body = body.child(MessageBar::new(message.clone()).intent(MessageIntent::Error));
        }
        if let Some(message) = &self.notice {
            body = body.child(Label::new(message.clone()).color(muted(&colors)));
        }
        div()
            .id("detail-pane")
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .bg(colors.surface)
            .child(header)
            .child(body.child(self.body(cx)))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use gpui::TestAppContext;
    use tokio::runtime::Runtime;
    use wiremock::matchers::{body_string, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    const FIXTURES: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rtbit-client/tests/fixtures"
    );

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(format!("{FIXTURES}/{name}")).unwrap()
    }

    /// A wiremock daemon serving one torrent's detail routes, with the bridge
    /// logged in and installed. Keep the returned runtime alive with the server.
    fn daemon(cx: &mut TestAppContext) -> (Arc<Runtime>, MockServer) {
        // Replies wake gpui tasks from tokio threads, which is real (not simulated) concurrency.
        cx.executor().allow_parking();
        let scratch = Bridge::new("http://127.0.0.1:1").unwrap();
        let runtime = scratch.runtime().clone();
        let server = runtime.block_on(async {
            let server = MockServer::start().await;
            let json =
                |body: String| ResponseTemplate::new(200).set_body_raw(body, "application/json");
            Mock::given(method("POST"))
                .and(path("/auth/login"))
                .respond_with(json(fixture("login.json")))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/torrents/7"))
                .respond_with(json(fixture("torrent.json")))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/torrents/7/trackers"))
                .respond_with(json(fixture("trackers.json")))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/torrents/7/peer_stats"))
                .respond_with(json(fixture("peers.json")))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/torrents/7/haves"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_bytes(vec![0b1000_0000u8])
                        .insert_header("x-bitfield-len", "10"),
                )
                .mount(&server)
                .await;
            server
        });
        let bridge = Bridge::new(&server.uri()).unwrap();
        let login = bridge.call(|client| async move {
            let mut client = client.lock().await;
            client.login("admin", "secret").await
        });
        runtime.block_on(login).unwrap().unwrap();
        cx.update(|cx| bridge.install(cx));
        (runtime, server)
    }

    /// Drive gpui until `done` holds. Replies arrive from tokio threads, so
    /// park, wait briefly in real time, and re-run.
    fn drive(cx: &mut TestAppContext, mut done: impl FnMut(&mut TestAppContext) -> bool) {
        for _ in 0..500 {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("bridge reply never arrived");
    }

    #[test]
    fn tabs_match_the_old_client_after_general() {
        let labels: Vec<&str> = TABS.iter().map(|(_, label)| *label).collect();
        assert_eq!(
            labels,
            [
                "General",
                "Files",
                "Peers",
                "Trackers",
                "HTTP sources",
                "Pieces"
            ]
        );
    }

    #[test]
    fn every_detail_tab_has_the_expected_named_empty_state() {
        assert_eq!(empty_state_message("general"), "No torrent selected.");
        assert_eq!(
            empty_state_message("files"),
            "Torrent metadata is still resolving."
        );
        assert_eq!(empty_state_message("peers"), "No connected peers.");
        assert_eq!(empty_state_message("trackers"), "No trackers (DHT-only).");
        assert_eq!(
            empty_state_message("pieces"),
            "Torrent metadata is still resolving."
        );
    }

    #[gpui::test]
    fn pieces_tab_shows_held_out_of_total(cx: &mut TestAppContext) {
        let (_runtime, _server) = daemon(cx);
        let pane = cx.new(DetailPane::new);
        pane.update(cx, |pane, cx| pane.select_torrent(7, cx));
        drive(cx, |cx| pane.read_with(cx, |p, _| p.snapshot().is_some()));
        pane.update(cx, |pane, cx| {
            pane.tabs.update(cx, |strip, _| strip.active = 5);
            assert_eq!(pane.active_tab(cx), "pieces");
        });
        pane.read_with(cx, |pane, _| {
            let snapshot = pane.snapshot().unwrap();
            assert_eq!(snapshot.pieces.have.iter().filter(|h| **h).count(), 1);
        });
    }

    #[gpui::test]
    fn selecting_a_torrent_loads_its_detail(cx: &mut TestAppContext) {
        let (_runtime, _server) = daemon(cx);
        let pane = cx.new(DetailPane::new);
        pane.update(cx, |pane, cx| pane.select_torrent(7, cx));
        drive(cx, |cx| pane.read_with(cx, |p, _| p.snapshot().is_some()));
        pane.read_with(cx, |pane, _| {
            let snapshot = pane.snapshot().unwrap();
            assert_eq!(snapshot.torrent.name.as_deref(), Some("example"));
            assert_eq!(snapshot.torrent.files.as_ref().map(Vec::len), Some(2));
            assert_eq!(snapshot.trackers.trackers.len(), 1);
            assert_eq!(snapshot.peers.peers.len(), 1);
            assert_eq!(snapshot.pieces.have.iter().filter(|h| **h).count(), 1);
            assert_eq!(pane.torrent_id(), Some(7));
        });
    }

    #[gpui::test]
    fn file_toggle_posts_the_new_selection(cx: &mut TestAppContext) {
        let (runtime, server) = daemon(cx);
        // skip.bin (index 1) is excluded in the fixture, so including it posts
        // {"included":true} to files/1.
        runtime.block_on(
            Mock::given(method("POST"))
                .and(path("/torrents/7/files/1/included"))
                .and(body_string(r#"{"included":true}"#))
                .respond_with(ResponseTemplate::new(200))
                .expect(1)
                .mount(&server),
        );
        let pane = cx.new(DetailPane::new);
        pane.update(cx, |pane, cx| pane.select_torrent(7, cx));
        drive(cx, |cx| pane.read_with(cx, |p, _| p.snapshot().is_some()));
        pane.update(cx, |pane, cx| pane.toggle_file(1, cx));
        // Wait for the daemon to see the post; the reload that follows is not needed here.
        let count_posts = |runtime: &Runtime, server: &MockServer| {
            runtime
                .block_on(server.received_requests())
                .unwrap()
                .iter()
                .filter(|r| {
                    r.method.as_str() == "POST" && r.url.path() == "/torrents/7/files/1/included"
                })
                .count()
        };
        drive(cx, |_| count_posts(&runtime, &server) == 1);
        assert_eq!(
            count_posts(&runtime, &server),
            1,
            "exactly one selection post reaches the daemon"
        );
        pane.read_with(cx, |p, _| {
            assert!(p.error().is_none(), "post must not fail")
        });
    }

    fn file(path: &str, included: bool) -> TorrentFile {
        TorrentFile {
            name: path.to_owned(),
            components: path.split('/').map(str::to_owned).collect(),
            length: 10,
            included,
            priority: if included { 1 } else { 0 },
        }
    }

    fn sample() -> Vec<TorrentFile> {
        vec![
            file("show/s1/e1.mkv", true),
            file("show/s1/e2.mkv", false),
            file("show/notes.txt", true),
            file("readme.txt", true),
        ]
    }

    #[test]
    fn tree_nests_folders_before_files() {
        let tree = file_tree(&sample(), &HashSet::new());
        let ids: Vec<&str> = tree.iter().map(|item| item.id.as_ref()).collect();
        assert_eq!(ids, ["dir:show", "file:3"]);
        let show = &tree[0];
        let ids: Vec<&str> = show.children.iter().map(|item| item.id.as_ref()).collect();
        assert_eq!(ids, ["dir:show/s1", "file:2"]);
        assert_eq!(show.children[0].children.len(), 2);
        assert!(show.badge.as_deref().unwrap().ends_with("Mixed"));
        assert!(
            show.children[0].children[1]
                .badge
                .as_deref()
                .unwrap()
                .ends_with("Do not download")
        );
    }

    #[test]
    fn collapsed_folders_stay_collapsed() {
        let collapsed: HashSet<SharedString> = [dir_id("show")].into_iter().collect();
        let tree = file_tree(&sample(), &collapsed);
        assert!(!tree[0].expanded);
        assert!(tree[0].children[0].expanded);
    }

    #[test]
    fn folder_covers_every_file_below_it() {
        let files = sample();
        assert_eq!(indices_under(&files, "dir:show"), [0, 1, 2]);
        assert_eq!(indices_under(&files, "dir:show/s1"), [0, 1]);
        assert_eq!(indices_under(&files, "file:3"), [3]);
        assert!(indices_under(&files, "file:9").is_empty());
        assert_eq!(inclusion(&files, &[0, 1]), CheckboxState::Indeterminate);
        assert_eq!(inclusion(&files, &[0, 2]), CheckboxState::Checked);
        assert_eq!(inclusion(&files, &[1]), CheckboxState::Unchecked);
    }

    #[test]
    fn new_selection_sets_only_the_changed_files() {
        let files = sample();
        assert_eq!(new_selection(&files, &[0, 1], true), [0, 1, 2, 3]);
        assert_eq!(new_selection(&files, &[0, 1, 2], false), [3]);
    }

    #[gpui::test]
    fn skipping_a_folder_posts_the_whole_selection(cx: &mut TestAppContext) {
        let (runtime, server) = daemon(cx);
        // Both fixture files sit at the root; skipping both leaves nothing selected.
        runtime.block_on(
            Mock::given(method("POST"))
                .and(path("/torrents/7/update_only_files"))
                .and(body_string(r#"{"only_files":[]}"#))
                .respond_with(ResponseTemplate::new(200))
                .expect(1)
                .mount(&server),
        );
        let pane = cx.new(DetailPane::new);
        pane.update(cx, |pane, cx| pane.select_torrent(7, cx));
        drive(cx, |cx| pane.read_with(cx, |p, _| p.snapshot().is_some()));
        pane.update(cx, |pane, cx| pane.set_included(&[0, 1, 0], false, cx));
        let count_posts = |runtime: &Runtime, server: &MockServer| {
            runtime
                .block_on(server.received_requests())
                .unwrap()
                .iter()
                .filter(|r| r.url.path() == "/torrents/7/update_only_files")
                .count()
        };
        drive(cx, |_| count_posts(&runtime, &server) == 1);
        pane.read_with(cx, |p, _| assert!(p.error().is_none()));
    }

    fn loaded(cx: &mut TestAppContext) -> (Arc<Runtime>, MockServer, Entity<DetailPane>) {
        let (runtime, server) = daemon(cx);
        let pane = cx.new(DetailPane::new);
        pane.update(cx, |pane, cx| pane.select_torrent(7, cx));
        drive(cx, |cx| pane.read_with(cx, |p, _| p.snapshot().is_some()));
        (runtime, server, pane)
    }

    fn count_posts(runtime: &Runtime, server: &MockServer, route: &str) -> usize {
        runtime
            .block_on(server.received_requests())
            .unwrap()
            .iter()
            .filter(|r| r.method.as_str() == "POST" && r.url.path() == route)
            .count()
    }

    fn field<'a>(fields: &'a [(&'static str, String)], key: &str) -> &'a str {
        fields
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.as_str())
            .unwrap_or_else(|| panic!("no {key} field"))
    }

    fn live_stats(state: TorrentState, finished: bool) -> TorrentStats {
        serde_json::from_value(serde_json::json!({
            "state": match state {
                TorrentState::Live => "live",
                TorrentState::Paused => "paused",
                TorrentState::Error => "error",
                TorrentState::Initializing => "initializing",
                TorrentState::Other => "other",
            },
            "progress_bytes": 4096,
            "total_bytes": 8192,
            "uploaded_bytes": 2048,
            "finished": finished,
            "live": {
                "download_speed": {"mbps": 1.0, "human_readable": "1 MiB/s"},
                "upload_speed": {"mbps": 0.5, "human_readable": "512 KiB/s"},
                "snapshot": {"connected_seeders": 3, "connected_leechers": 2},
                "time_remaining": {"duration": {"secs": 90, "nanos": 0}, "human_readable": "1m 30s"}
            }
        }))
        .unwrap()
    }

    #[gpui::test]
    fn general_tab_information_lists_name_hash_path_size_and_pieces(cx: &mut TestAppContext) {
        let (_r, _s, pane) = loaded(cx);
        pane.read_with(cx, |p, _| {
            let info = information_fields(p.snapshot().unwrap(), p.stats());
            let keys: Vec<&str> = info.iter().map(|(k, _)| *k).collect();
            assert_eq!(
                keys,
                [
                    "Name",
                    "Info hash",
                    "Save path",
                    "Total size",
                    "Pieces",
                    "Category",
                    "Tags"
                ]
            );
            assert_eq!(field(&info, "Name"), "example");
            assert_eq!(field(&info, "Info hash"), "abc");
            assert_eq!(field(&info, "Save path"), "/data");
            assert_eq!(field(&info, "Total size"), "150 B");
            assert_eq!(field(&info, "Pieces"), "1 / 10 (10.0%)");
        });
    }

    #[gpui::test]
    fn general_state_follows_live_stats_not_the_stat_less_detail_route(cx: &mut TestAppContext) {
        let (_r, _s, pane) = loaded(cx);
        // The detail route sends no stats: the bug showed "—" here forever.
        pane.read_with(cx, |p, _| {
            let transfer = transfer_fields(p.snapshot().unwrap(), p.stats());
            assert_eq!(field(&transfer, "State"), "—");
        });
        for (state, finished, label) in [
            (TorrentState::Live, false, "Downloading"),
            (TorrentState::Live, true, "Seeding"),
            (TorrentState::Paused, false, "Paused"),
            (TorrentState::Error, false, "Error"),
        ] {
            pane.update(cx, |p, cx| {
                p.set_live_stats(Some(live_stats(state, finished)), cx);
            });
            pane.read_with(cx, |p, _| {
                let transfer = transfer_fields(p.snapshot().unwrap(), p.stats());
                assert_eq!(field(&transfer, "State"), label);
            });
        }
    }

    #[gpui::test]
    fn general_transfer_group_shows_progress_ratio_speeds_eta_and_peers(cx: &mut TestAppContext) {
        let (_r, _s, pane) = loaded(cx);
        pane.update(cx, |p, cx| {
            p.set_live_stats(Some(live_stats(TorrentState::Live, false)), cx);
        });
        pane.read_with(cx, |p, _| {
            let t = transfer_fields(p.snapshot().unwrap(), p.stats());
            let keys: Vec<&str> = t.iter().map(|(k, _)| *k).collect();
            assert_eq!(
                keys,
                [
                    "State",
                    "Progress",
                    "Downloaded",
                    "Uploaded",
                    "Share ratio",
                    "Download speed",
                    "Upload speed",
                    "ETA",
                    "Peers"
                ]
            );
            assert_eq!(field(&t, "Progress"), "50.0% (4.0 KiB / 8.0 KiB)");
            assert_eq!(field(&t, "Downloaded"), "4.0 KiB");
            assert_eq!(field(&t, "Uploaded"), "2.0 KiB");
            assert_eq!(field(&t, "Share ratio"), "0.50");
            assert_eq!(field(&t, "Download speed"), "1.0 MiB/s");
            assert_eq!(field(&t, "Upload speed"), "512.0 KiB/s");
            assert_eq!(field(&t, "ETA"), "1m 30s");
            assert_eq!(field(&t, "Peers"), "3 seeds, 2 peers (1 connected)");
            let info = information_fields(p.snapshot().unwrap(), p.stats());
            assert_eq!(field(&info, "Total size"), "8.0 KiB");
        });
    }

    #[gpui::test]
    fn clear_drops_live_stats(cx: &mut TestAppContext) {
        let (_r, _s, pane) = loaded(cx);
        pane.update(cx, |p, cx| {
            p.set_live_stats(Some(live_stats(TorrentState::Live, false)), cx);
            p.clear(cx);
        });
        pane.read_with(cx, |p, _| assert!(p.stats().is_none()));
    }

    #[gpui::test]
    fn copy_info_hash_writes_the_hash_to_the_clipboard(cx: &mut TestAppContext) {
        let (_r, _s, pane) = loaded(cx);
        pane.update(cx, |p, cx| p.copy_info_hash(cx));
        let copied = cx
            .update(|cx| cx.read_clipboard(gpui::ClipboardKind::Standard))
            .and_then(|item| item.text());
        assert_eq!(copied.as_deref(), Some("abc"));
    }

    #[test]
    fn share_ratio_handles_zero_download() {
        assert_eq!(share_ratio(0, 0), "0.00");
        assert_eq!(share_ratio(5, 0), "∞");
        assert_eq!(share_ratio(1, 4), "0.25");
    }

    #[test]
    fn piece_counts_are_counts_not_bytes() {
        for (have, total) in [(0, 0), (1, 10), (2048, 4096)] {
            let text = piece_count_text(have, total);
            assert!(!text.contains('B'), "{text}");
            assert!(!text.contains("KiB"), "{text}");
        }
        assert_eq!(piece_count_text(0, 0), "0 / 0");
        assert_eq!(piece_count_text(2048, 4096), "2048 / 4096 (50.0%)");
    }

    #[gpui::test]
    fn general_tab_is_the_default_tab(cx: &mut TestAppContext) {
        let (_r, _s, pane) = loaded(cx);
        pane.read_with(cx, |p, cx| assert_eq!(p.active_tab(cx), "general"));
    }

    #[gpui::test]
    fn files_tab_tree_lists_fixture_files_with_sizes_and_priority(cx: &mut TestAppContext) {
        let (_r, _s, pane) = loaded(cx);
        pane.read_with(cx, |p, _| {
            let files = p.files().unwrap();
            let tree = file_tree(&files, &HashSet::new());
            let ids: Vec<&str> = tree.iter().map(|i| i.id.as_ref()).collect();
            assert_eq!(ids, ["file:0", "file:1"]);
            assert_eq!(tree[0].badge.as_deref(), Some("100 B  Normal"));
            assert_eq!(tree[1].badge.as_deref(), Some("50 B  Do not download"));
        });
    }

    #[test]
    fn priority_label_maps_daemon_levels() {
        assert_eq!(priority_label(0), "Do not download");
        assert_eq!(priority_label(1), "Normal");
        assert_eq!(priority_label(6), "High");
        assert_eq!(priority_label(7), "Maximum");
        assert_eq!(node_priority(&sample(), &[0]), Some(1));
        assert_eq!(node_priority(&sample(), &[0, 1]), None);
    }

    #[gpui::test]
    fn peers_tab_shows_the_peer_row(cx: &mut TestAppContext) {
        let (_r, _s, pane) = loaded(cx);
        pane.read_with(cx, |p, _| {
            let rows = peer_rows(p.snapshot().unwrap());
            assert_eq!(rows.len(), 1);
            assert_eq!(
                rows[0],
                [
                    "1.2.3.4:6881",
                    "Transmission 4.0.5",
                    "D U P X",
                    "50.0%",
                    "2.0 KiB/s",
                    "",
                    "20 B",
                    "5 B"
                ]
            );
        });
    }

    #[test]
    fn peer_list_parsing() {
        assert_eq!(
            parse_peer_list("1.2.3.4:6881, [::1]:51413\n5.6.7.8:1").unwrap(),
            ["1.2.3.4:6881", "[::1]:51413", "5.6.7.8:1"]
        );
        assert!(parse_peer_list("  ").is_err());
        assert!(parse_peer_list("1.2.3.4").is_err());
    }

    #[gpui::test]
    fn trackers_tab_shows_status_and_swarm_counts(cx: &mut TestAppContext) {
        let (_r, _s, pane) = loaded(cx);
        pane.read_with(cx, |p, _| {
            let rows = tracker_rows(p.snapshot().unwrap());
            assert_eq!(
                rows,
                [["http://tracker.example/announce", "Working", "4", "1"]]
            );
        });
    }

    #[gpui::test]
    fn empty_tracker_is_refused_without_dropping_selection(cx: &mut TestAppContext) {
        let (_runtime, _server, pane) = loaded(cx);
        pane.update(cx, |pane, cx| pane.add_tracker(cx));
        pane.read_with(cx, |pane, _| {
            assert_eq!(pane.torrent_id(), Some(7));
            assert_eq!(pane.error(), Some("Tracker URL cannot be empty."));
        });
    }

    #[gpui::test]
    fn adding_tracker_posts_refreshes_and_reports_success(cx: &mut TestAppContext) {
        let (runtime, server, pane) = loaded(cx);
        runtime.block_on(async {
            Mock::given(method("POST"))
                .and(path("/torrents/7/trackers"))
                .and(body_string(
                    r#"{"trackers":["https://new.example/announce"]}"#,
                ))
                .respond_with(ResponseTemplate::new(200))
                .mount(&server)
                .await;
        });
        pane.update(cx, |pane, cx| {
            pane.tracker_input.update(cx, |input, cx| {
                input.set_value("https://new.example/announce", cx)
            });
            pane.add_tracker(cx);
        });
        drive(cx, |_| {
            count_posts(&runtime, &server, "/torrents/7/trackers") == 1
        });
        drive(cx, |cx| pane.read_with(cx, |pane, _| pane.notice.is_some()));
        pane.read_with(cx, |pane, cx| {
            assert_eq!(pane.torrent_id(), Some(7));
            assert_eq!(pane.notice.as_deref(), Some("Tracker added."));
            assert!(pane.error().is_none());
            assert!(pane.tracker_input.read(cx).text().is_empty());
        });
    }

    #[gpui::test]
    fn refused_tracker_keeps_input_and_selection(cx: &mut TestAppContext) {
        let (runtime, server, pane) = loaded(cx);
        runtime.block_on(async {
            Mock::given(method("POST"))
                .and(path("/torrents/7/trackers"))
                .respond_with(ResponseTemplate::new(400).set_body_string("invalid tracker URL"))
                .mount(&server)
                .await;
        });
        pane.update(cx, |pane, cx| {
            pane.tracker_input
                .update(cx, |input, cx| input.set_value("not-a-url", cx));
            pane.add_tracker(cx);
        });
        drive(cx, |cx| {
            pane.read_with(cx, |pane, _| pane.error().is_some())
        });
        pane.read_with(cx, |pane, cx| {
            assert_eq!(pane.torrent_id(), Some(7));
            assert!(pane.error().is_some());
            assert_eq!(pane.tracker_input.read(cx).text(), "not-a-url");
        });
    }

    #[gpui::test]
    fn pieces_tab_text_reports_one_of_ten(cx: &mut TestAppContext) {
        let (_r, _s, pane) = loaded(cx);
        pane.read_with(cx, |p, _| {
            assert_eq!(
                pieces_text(p.snapshot().unwrap()),
                "Pieces held: 1 of 10 (10.0%)"
            );
        });
    }

    #[gpui::test]
    fn tab_switch_follows_the_strip(cx: &mut TestAppContext) {
        let (_r, _s, pane) = loaded(cx);
        for (i, (id, _)) in TABS.iter().enumerate() {
            pane.update(cx, |pane, cx| {
                pane.tabs.update(cx, |strip, _| strip.active = i);
                assert_eq!(pane.active_tab(cx), *id);
            });
        }
    }

    #[gpui::test]
    fn toggle_node_on_an_excluded_file_posts_included_true(cx: &mut TestAppContext) {
        let (runtime, server, pane) = loaded(cx);
        runtime.block_on(
            Mock::given(method("POST"))
                .and(path("/torrents/7/files/1/included"))
                .and(body_string(r#"{"included":true}"#))
                .respond_with(ResponseTemplate::new(200))
                .mount(&server),
        );
        pane.update(cx, |pane, cx| pane.toggle_node("file:1", cx));
        drive(cx, |_| {
            count_posts(&runtime, &server, "/torrents/7/files/1/included") == 1
        });
        pane.read_with(cx, |p, _| assert!(p.error().is_none()));
    }

    #[gpui::test]
    fn toggle_node_on_an_included_file_posts_included_false(cx: &mut TestAppContext) {
        let (runtime, server, pane) = loaded(cx);
        runtime.block_on(
            Mock::given(method("POST"))
                .and(path("/torrents/7/files/0/included"))
                .and(body_string(r#"{"included":false}"#))
                .respond_with(ResponseTemplate::new(200))
                .mount(&server),
        );
        pane.update(cx, |pane, cx| pane.toggle_node("file:0", cx));
        drive(cx, |_| {
            count_posts(&runtime, &server, "/torrents/7/files/0/included") == 1
        });
    }

    #[gpui::test]
    fn including_an_already_included_file_posts_nothing(cx: &mut TestAppContext) {
        let (runtime, server, pane) = loaded(cx);
        pane.update(cx, |pane, cx| pane.set_included(&[0], true, cx));
        cx.run_until_parked();
        assert_eq!(
            count_posts(&runtime, &server, "/torrents/7/files/0/included"),
            0
        );
    }

    #[gpui::test]
    fn failed_file_post_shows_an_error(cx: &mut TestAppContext) {
        let (runtime, server, pane) = loaded(cx);
        runtime.block_on(
            Mock::given(method("POST"))
                .and(path("/torrents/7/files/1/included"))
                .respond_with(ResponseTemplate::new(500))
                .mount(&server),
        );
        pane.update(cx, |pane, cx| pane.toggle_file(1, cx));
        drive(cx, |cx| pane.read_with(cx, |p, _| p.error().is_some()));
    }

    #[gpui::test]
    fn clear_drops_the_snapshot_and_selection(cx: &mut TestAppContext) {
        let (_r, _s, pane) = loaded(cx);
        pane.update(cx, |pane, cx| {
            pane.select_node("file:0".into(), cx);
            assert!(pane.selected_node().is_some());
            pane.clear(cx);
        });
        pane.read_with(cx, |p, _| {
            assert!(p.snapshot().is_none());
            assert_eq!(p.torrent_id(), None);
            assert!(p.selected_node().is_none());
        });
    }

    #[gpui::test]
    fn toggle_without_a_loaded_torrent_is_ignored(cx: &mut TestAppContext) {
        let (runtime, server) = daemon(cx);
        let pane = cx.new(DetailPane::new);
        pane.update(cx, |pane, cx| {
            pane.toggle_file(0, cx);
            pane.toggle_node("file:0", cx);
        });
        cx.run_until_parked();
        assert_eq!(
            count_posts(&runtime, &server, "/torrents/7/files/0/included"),
            0
        );
    }
}
