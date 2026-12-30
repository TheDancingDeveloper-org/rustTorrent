//! Main screen: the live torrent table and the row context menu. The window's menu bar and
//! toolbar live in the shell and reach this screen through [`MainCommand`].
//!
//! Rows come from the bridge snapshot poll. Sorting happens here, not in
//! `DataTable`: `DataTable` sorts by display text, which orders sizes and
//! speeds wrongly. The right click comes from `DataTable::on_row_context_menu`;
//! the painted table bounds are kept only to place a keyboard-opened menu.
//! The status/category/tag/tracker filters are drawn by the shell's sidebar from
//! [`MainScreen::sidebar_sections`], so there is one sidebar, not two.

use std::cell::Cell;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;

use fluent_core::{AsyncResource, ThemeProvider as _};
use fluent_layout::{
    ContextMenu, ContextMenuItem, DataCell, DataCellAlign, DataColumn, DataRow, DataSortDirection,
    DataTable, MessageBar, MessageIntent, Toast, ToastHost, ToastStack,
};
use fluent_primitives::{
    Button, ButtonAppearance, Icon, IconSize, Label, LabelSize, ProgressBar, Switch, TextInput,
};
use gpui::{
    AnyElement, App, AsyncApp, Bounds, ClipboardItem, Context, Entity, FocusHandle, Focusable as _,
    IntoElement, KeyBinding, KeyDownEvent, MouseButton, Pixels, Point, Render, SharedString,
    Subscription, Task, WeakEntity, Window, actions, canvas, div, prelude::*, px,
};
use rtbit_client::{QueueMove, Torrent, TorrentState, TorrentToggle};
use rtbit_ui_core::{AddRequest, AddSource, RowAction, Snapshot, StatusFilter, format, map_error};

use crate::bridge::{Bridge, LOST_AFTER_FAILURES, PollHealth, Poller, fetch_snapshot};
use crate::screens::add_dialog::{AddDialog, AddDialogEvent};
use crate::screens::bulk_edit_dialog::{BulkEditDialog, BulkEditDialogEvent, BulkEditRequest};
use crate::screens::category_dialog::{CategoryDialog, CategoryDialogEvent};
use crate::screens::detail::DetailPane;
use crate::screens::limits_dialog::{LimitsDialog, LimitsDialogEvent, TorrentLimits};
use crate::screens::torrent_edit_dialog::{
    TorrentEditDialog, TorrentEditDialogEvent, TorrentEditKind,
};
use crate::table_prefs::TablePrefs;
use crate::widgets::modal;
use crate::widgets::sidebar::{SideItem, muted, section_caption};
use crate::widgets::status_bar::StatusBar;

actions!(
    main_screen,
    [
        OpenAdd,
        PasteMagnet,
        DeleteSelected,
        TogglePause,
        SelectAll,
        FocusFilter,
        Refresh,
        OpenContextMenu,
        ForceStart,
        Reannounce,
        QueueTop,
        QueueUp,
        QueueDown,
        QueueBottom,
        EditLimits,
        ToggleSequential,
        ToggleFirstLast,
        OpenFolder,
        CopyInfoHash,
        ExportTorrent
    ]
);

/// Shortcut labels shown in the context menu and command palette, next to the
/// bindings in [`bind_keys`].
pub mod shortcut {
    pub const FORCE_START: &str = "Ctrl+Shift+F";
    pub const REANNOUNCE: &str = "Ctrl+R";
    pub const QUEUE_TOP: &str = "Alt+Home";
    pub const QUEUE_UP: &str = "Alt+Up";
    pub const QUEUE_DOWN: &str = "Alt+Down";
    pub const QUEUE_BOTTOM: &str = "Alt+End";
    pub const LIMITS: &str = "Ctrl+L";
    pub const SEQUENTIAL: &str = "Ctrl+Shift+S";
    pub const FIRST_LAST: &str = "Ctrl+Shift+L";
    pub const OPEN_FOLDER: &str = "Ctrl+E";
    pub const COPY_HASH: &str = "Ctrl+Shift+C";
    pub const EXPORT: &str = "Ctrl+Shift+E";
}

/// Daemon reachability changes the shell reacts to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MainEvent {
    /// Polls keep failing; the next attempt is in `retry_in_secs`.
    DaemonLost { retry_in_secs: u64 },
    /// A poll succeeded after the daemon was reported lost.
    DaemonRecovered,
    /// The daemon refused the session; show the connect screen.
    Unauthorised,
}

/// A command the window's menu bar and toolbar send to the main screen. The keyboard
/// shortcuts' action handlers call [`MainScreen::run`] with the same value, so a menu item,
/// a toolbar button and a shortcut share one code path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MainCommand {
    /// Open the add dialog (Ctrl+O). Ignored while it is already open.
    Add,
    /// Resume the selection.
    Start,
    /// Pause the selection.
    Pause,
    /// Delete the selection, after asking (Delete).
    Delete,
    /// Mark every visible row (Ctrl+A).
    SelectAll,
    /// Fetch a fresh snapshot (F5).
    Refresh,
}

/// Key context of the main screen. Its shortcuts are bound to this context only.
pub const KEY_CONTEXT: &str = "MainScreen";

/// Contexts for the shortcuts that would clash with typing: Space, Delete, Ctrl+A and Ctrl+V
/// stay with a focused text field.
const OUTSIDE_TEXT_INPUT: &str = "MainScreen && !TextInput";

/// Height of the bottom detail pane.
const DETAIL_HEIGHT: f32 = 260.0;

/// Bind the main-screen shortcuts. Call once at startup.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-o", OpenAdd, Some(KEY_CONTEXT)),
        KeyBinding::new("ctrl-v", PasteMagnet, Some(OUTSIDE_TEXT_INPUT)),
        KeyBinding::new("delete", DeleteSelected, Some(OUTSIDE_TEXT_INPUT)),
        KeyBinding::new("space", TogglePause, Some(OUTSIDE_TEXT_INPUT)),
        KeyBinding::new("ctrl-a", SelectAll, Some(OUTSIDE_TEXT_INPUT)),
        KeyBinding::new("ctrl-f", FocusFilter, Some(KEY_CONTEXT)),
        KeyBinding::new("f5", Refresh, Some(KEY_CONTEXT)),
        KeyBinding::new("shift-f10", OpenContextMenu, Some(OUTSIDE_TEXT_INPUT)),
        KeyBinding::new("menu", OpenContextMenu, Some(OUTSIDE_TEXT_INPUT)),
        KeyBinding::new("ctrl-shift-f", ForceStart, Some(OUTSIDE_TEXT_INPUT)),
        KeyBinding::new("ctrl-r", Reannounce, Some(OUTSIDE_TEXT_INPUT)),
        KeyBinding::new("alt-home", QueueTop, Some(OUTSIDE_TEXT_INPUT)),
        KeyBinding::new("alt-up", QueueUp, Some(OUTSIDE_TEXT_INPUT)),
        KeyBinding::new("alt-down", QueueDown, Some(OUTSIDE_TEXT_INPUT)),
        KeyBinding::new("alt-end", QueueBottom, Some(OUTSIDE_TEXT_INPUT)),
        KeyBinding::new("ctrl-l", EditLimits, Some(OUTSIDE_TEXT_INPUT)),
        KeyBinding::new("ctrl-shift-s", ToggleSequential, Some(OUTSIDE_TEXT_INPUT)),
        KeyBinding::new("ctrl-shift-l", ToggleFirstLast, Some(OUTSIDE_TEXT_INPUT)),
        KeyBinding::new("ctrl-e", OpenFolder, Some(OUTSIDE_TEXT_INPUT)),
        KeyBinding::new("ctrl-shift-c", CopyInfoHash, Some(OUTSIDE_TEXT_INPUT)),
        KeyBinding::new("ctrl-shift-e", ExportTorrent, Some(OUTSIDE_TEXT_INPUT)),
    ]);
}

/// Torrent table, toolbar and context menu. Owns the snapshot the poll fills.
pub struct MainScreen {
    pub(crate) snapshot: AsyncResource<Snapshot, String>,
    filter: StatusFilter,
    category_filter: Option<String>,
    tag_filter: Option<String>,
    tracker_filter: Option<String>,
    status: Entity<StatusBar>,
    /// Detail pane for the selected row.
    detail: Entity<DetailPane>,
    /// Selected row id (the daemon id, or the info hash when the daemon omits one).
    selected: Option<String>,
    /// Rows marked by Select all or a Shift+arrow range.
    marked: HashSet<String>,
    /// Fixed end of a Shift+arrow range selection.
    selection_anchor: Option<String>,
    detail_open: bool,
    /// Case-insensitive name filter typed in the filter box.
    query: String,
    filter_input: Entity<TextInput>,
    focus: FocusHandle,
    autofocused: bool,
    /// Set while the delete confirmation is on screen.
    delete_prompt: bool,
    /// Holds focus while the remove prompt is open, so keys go to the prompt.
    delete_focus: FocusHandle,
    /// Whether focus has been moved for the current prompt state.
    delete_focused: bool,
    /// What held focus before the prompt opened, to give it back.
    delete_return: Option<FocusHandle>,
    /// Whether to also remove downloaded files on delete (safe default: `false`).
    delete_with_files: bool,
    sort: Option<(String, DataSortDirection)>,
    /// Column widths overriding the defaults, persisted with the sort.
    prefs: TablePrefs,
    prefs_path: Option<PathBuf>,
    menu: Option<Entity<ContextMenu>>,
    /// Where the table was last painted, to place a keyboard-opened menu.
    table_geometry: Rc<Cell<TableGeometry>>,
    action_error: Option<String>,
    applied_generation: u64,
    /// Add-torrent dialog, while it is open.
    add: Option<Entity<AddDialog>>,
    _add_events: Option<Subscription>,
    _add_send: Option<Task<()>>,
    _add_preview: Option<Task<()>>,
    _add_tags: Option<Task<()>>,
    bulk_edit: Option<Entity<BulkEditDialog>>,
    _bulk_edit_events: Option<Subscription>,
    category_dialog: Option<Entity<CategoryDialog>>,
    _category_events: Option<Subscription>,
    torrent_edit: Option<Entity<TorrentEditDialog>>,
    _torrent_edit_events: Option<Subscription>,
    limits_dialog: Option<Entity<LimitsDialog>>,
    _limits_events: Option<Subscription>,
    /// True while the shell talks to the managed local engine: the payload is on
    /// this computer, so "Open containing folder" can work.
    local_mode: bool,
    /// Categories fetched from the daemon, for the sidebar and add dialog.
    defined_categories: Vec<rtbit_client::Category>,
    _category_load: Option<Task<()>>,
    toasts: Entity<ToastHost>,
    daemon_lost: bool,
    pub(crate) _poller: Option<Poller>,
    pub(crate) _load: Option<Task<()>>,
    _action: Option<Task<()>>,
}

impl MainScreen {
    #[must_use]
    pub fn new(status: Entity<StatusBar>, cx: &mut Context<Self>) -> Self {
        let me = cx.weak_entity();
        let filter_input = cx.new(|_| {
            TextInput::new()
                .placeholder("Filter torrents… (Ctrl+F)")
                .on_change(move |text, app| {
                    let _ = me.update(app, |screen, cx| screen.set_query(text.to_string(), cx));
                })
        });
        // Tests must not read or write the real config directory.
        let prefs_path = if cfg!(test) {
            None
        } else {
            TablePrefs::default_path()
        };
        let prefs = prefs_path
            .as_deref()
            .map(TablePrefs::load)
            .unwrap_or_default();
        let sort = prefs.sort.clone().map(|(column, ascending)| {
            let direction = if ascending {
                DataSortDirection::Ascending
            } else {
                DataSortDirection::Descending
            };
            (column, direction)
        });
        Self {
            snapshot: AsyncResource::new(),
            filter: prefs
                .status
                .as_deref()
                .and_then(parse_status)
                .unwrap_or(StatusFilter::All),
            category_filter: prefs.category.clone(),
            tag_filter: prefs.tag.clone(),
            tracker_filter: prefs.tracker.clone(),
            status,
            detail: {
                let me = cx.weak_entity();
                cx.new(|cx| {
                    let mut pane = DetailPane::new(cx);
                    pane.set_on_close(move |_, app| {
                        let _ = me.update(app, |screen, cx| screen.close_detail(cx));
                    });
                    pane
                })
            },
            selected: None,
            marked: HashSet::new(),
            selection_anchor: None,
            detail_open: false,
            query: String::new(),
            filter_input,
            focus: cx.focus_handle(),
            autofocused: false,
            delete_prompt: false,
            delete_focus: cx.focus_handle(),
            delete_focused: false,
            delete_return: None,
            delete_with_files: false,
            sort,
            prefs,
            prefs_path,
            menu: None,
            table_geometry: Rc::default(),
            action_error: None,
            applied_generation: 0,
            add: None,
            _add_events: None,
            _add_send: None,
            _add_preview: None,
            _add_tags: None,
            bulk_edit: None,
            category_dialog: None,
            _category_events: None,
            _bulk_edit_events: None,
            torrent_edit: None,
            _torrent_edit_events: None,
            limits_dialog: None,
            _limits_events: None,
            local_mode: false,
            defined_categories: Vec::new(),
            _category_load: None,
            toasts: cx.new(ToastHost::new),
            daemon_lost: false,
            _poller: None,
            _load: None,
            _action: None,
        }
    }

    /// Select `row` and open the detail pane on it, as a double click does.
    pub fn select_and_open_detail(&mut self, row: &str, cx: &mut Context<Self>) {
        self.selected = Some(row.to_owned());
        self.open_detail(cx);
    }

    /// Select `row` and open the detail pane on it, as a double click does.
    #[cfg(test)]
    pub(crate) fn open_detail_for_test(&mut self, row: &str, cx: &mut Context<Self>) {
        self.select_and_open_detail(row, cx);
    }

    #[cfg(test)]
    pub(crate) fn detail_pane(&self) -> Entity<DetailPane> {
        self.detail.clone()
    }

    /// Whether the bottom detail pane is open.
    #[must_use]
    pub fn detail_open(&self) -> bool {
        self.detail_open
    }

    /// Whether the add-torrent dialog is open.
    #[must_use]
    pub fn add_open(&self) -> bool {
        self.add.is_some()
    }

    /// Whether at least one daemon snapshot has loaded.
    #[must_use]
    pub fn is_loaded(&self) -> bool {
        self.snapshot.value().is_some()
    }

    /// Whether the daemon is reported lost. Actions that need it are refused meanwhile.
    #[must_use]
    pub fn daemon_lost(&self) -> bool {
        self.daemon_lost
    }

    /// Fold a poll outcome into the lost state and tell the shell on a change.
    fn on_poll_health(&mut self, health: PollHealth, cx: &mut Context<Self>) {
        // The poll runs while Settings or RSS is on screen, when this screen does not
        // render, so push the resolved snapshot to the status bar here, not only in render.
        self.apply_to_status(cx);
        match health {
            PollHealth::Ok => {
                if std::mem::take(&mut self.daemon_lost) {
                    cx.emit(MainEvent::DaemonRecovered);
                    cx.notify();
                }
                self.refresh_categories(cx);
            }
            PollHealth::Failing { failures, retry_in } if failures >= LOST_AFTER_FAILURES => {
                self.daemon_lost = true;
                cx.emit(MainEvent::DaemonLost {
                    retry_in_secs: retry_in.as_secs(),
                });
                cx.notify();
            }
            PollHealth::Failing { .. } => {}
            PollHealth::Unauthorised => {
                self.daemon_lost = false;
                self._poller = None;
                cx.emit(MainEvent::Unauthorised);
            }
        }
    }

    /// Refuse an action that needs the daemon while it is lost.
    fn refuse_if_lost(&mut self, cx: &mut Context<Self>) -> bool {
        if self.daemon_lost {
            self.action_error = Some("Lost connection to daemon.".to_owned());
            cx.notify();
        }
        self.daemon_lost
    }

    /// Open the add-torrent dialog over the table.
    pub(crate) fn open_add(&mut self, cx: &mut Context<Self>) {
        if self.refuse_if_lost(cx) {
            return;
        }
        self.menu = None;
        let categories = self.defined_categories.clone();
        let dialog = cx.new(|cx| AddDialog::with_categories(categories, cx));
        let events = cx.subscribe(
            &dialog,
            |screen: &mut Self, dialog: Entity<AddDialog>, event: &AddDialogEvent, cx| match event {
                AddDialogEvent::Cancel => screen.close_add(cx),
                AddDialogEvent::Submit(requests) => screen.send_add(dialog, requests.clone(), cx),
                AddDialogEvent::Preview(source) => screen.preview_add(dialog, source.clone(), cx),
            },
        );
        self.load_add_tags(&dialog, cx);
        self.add = Some(dialog);
        self._add_events = Some(events);
        cx.notify();
    }

    pub(crate) fn open_add_with_magnet(&mut self, magnet: &str, cx: &mut Context<Self>) {
        self.open_add(cx);
        if let Some(dialog) = &self.add {
            dialog.update(cx, |dialog, cx| dialog.prefill_magnet(magnet.trim(), cx));
        }
    }

    pub(crate) fn open_add_with_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        self.open_add(cx);
        if paths.is_empty() {
            return;
        }
        let Some(dialog) = &self.add else { return };
        let dialog = dialog.clone();
        let paths = paths.to_owned();
        let task = cx.background_executor().spawn(async move {
            paths
                .into_iter()
                .map(|path| {
                    let name = path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("torrent")
                        .to_owned();
                    (name, std::fs::read(path))
                })
                .collect::<Vec<_>>()
        });
        cx.spawn(async move |_, cx| {
            let results = task.await;
            dialog.update(cx, |dialog, cx| {
                let mut files = Vec::new();
                for (name, result) in results {
                    match result {
                        Ok(bytes) => files.push((name, bytes)),
                        Err(err) => {
                            dialog.set_error(format!("could not read torrent: {err}"), cx);
                            return;
                        }
                    }
                }
                dialog.set_files(files, cx);
            });
        })
        .detach();
    }

    pub(crate) fn show_not_torrent_toast(&mut self, cx: &mut Context<Self>) {
        ToastStack::push(
            Toast::new("not-torrent", "That drop is not a torrent.").intent(MessageIntent::Warning),
            cx,
        );
    }

    /// Read a trimmed magnet link from the clipboard, if one is present.
    fn clipboard_magnet(cx: &gpui::App) -> Option<String> {
        cx.read_clipboard(gpui::ClipboardKind::Standard)
            .and_then(|item| item.text())
            .map(|text| text.trim().to_owned())
            .filter(|text| text.starts_with("magnet:?"))
    }

    /// Single route for both File > Add magnet link… (`require_clipboard = false`) and
    /// the Ctrl+V shortcut (`require_clipboard = true`).
    fn open_magnet_add(&mut self, require_clipboard: bool, cx: &mut Context<Self>) {
        if self.add.is_some() {
            return;
        }
        match Self::clipboard_magnet(cx) {
            Some(magnet) => self.open_add_with_magnet(&magnet, cx),
            None if !require_clipboard => self.open_add(cx),
            None => {}
        }
    }

    /// Close the add dialog. Nothing is sent.
    fn close_add(&mut self, cx: &mut Context<Self>) {
        self.add = None;
        self._add_events = None;
        self._add_preview = None;
        self._add_tags = None;
        self.autofocused = false;
        cx.notify();
    }

    /// Send an add request through the bridge. The dialog closes on success and
    /// shows the daemon's reason on failure.
    fn send_add(
        &mut self,
        dialog: Entity<AddDialog>,
        requests: Vec<AddRequest>,
        cx: &mut Context<Self>,
    ) {
        if !cx.has_global::<Bridge>() {
            dialog.update(cx, |dialog, cx| {
                dialog.refused("Not connected to a daemon.".to_owned(), cx);
            });
            return;
        }
        let rx = cx.global::<Bridge>().call(move |client| async move {
            // A magnet add waits for metadata from the swarm. Work on a clone, so the
            // poll and every other action keep the shared client meanwhile.
            let mut client = client.lock().await.clone();
            for request in requests {
                request.send(&mut client).await?;
            }
            Ok(())
        });
        self._add_send = Some(
            cx.spawn(async move |view: WeakEntity<Self>, cx: &mut AsyncApp| {
                let reply = match rx.await {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(err)) => Err(map_error(&err)),
                    Err(_) => Err("request cancelled".to_owned()),
                };
                let _ = view.update(cx, |screen, cx| match reply {
                    Ok(()) => {
                        screen.close_add(cx);
                        ToastStack::push(
                            Toast::new("add-torrent", "Torrent added.")
                                .intent(MessageIntent::Success),
                            cx,
                        );
                        screen.refresh(cx);
                    }
                    Err(message) => dialog.update(cx, |dialog, cx| dialog.refused(message, cx)),
                });
            }),
        );
    }

    /// Read a torrent's metadata and file list without adding it: a magnet is
    /// resolved first, then the `.torrent` bytes go through `list_only`.
    fn preview_add(
        &mut self,
        dialog: Entity<AddDialog>,
        source: AddSource,
        cx: &mut Context<Self>,
    ) {
        let Some(bridge) = cx.try_global::<Bridge>() else {
            dialog.update(cx, |dialog, cx| {
                dialog.set_preview(Err("not connected to a daemon".to_owned()), cx);
            });
            return;
        };
        let rx = bridge.call(move |client| async move {
            // A clone, for the same reason as in `send_add`.
            let mut client = client.lock().await.clone();
            let bytes = match source {
                AddSource::Magnet(magnet) => client.resolve_magnet(&magnet).await?,
                AddSource::File { bytes, .. } => bytes,
            };
            let params = rtbit_client::AddParams {
                list_only: true,
                ..Default::default()
            };
            client.add_with(&bytes, false, &params).await
        });
        self._add_preview = Some(cx.spawn(async move |_, cx: &mut AsyncApp| {
            let reply = match rx.await {
                Ok(Ok(added)) => added
                    .details
                    .ok_or_else(|| "the daemon sent no metadata".to_owned()),
                Ok(Err(err)) => Err(map_error(&err)),
                Err(_) => Err("request cancelled".to_owned()),
            };
            dialog.update(cx, |dialog, cx| dialog.set_preview(reply, cx));
        }));
    }

    /// Fill the add dialog's tag chips from the daemon's tag registry.
    fn load_add_tags(&mut self, dialog: &Entity<AddDialog>, cx: &mut Context<Self>) {
        let Some(bridge) = cx.try_global::<Bridge>() else {
            return;
        };
        let rx = bridge.call(move |client| async move { client.lock().await.list_tags().await });
        let dialog = dialog.downgrade();
        self._add_tags = Some(cx.spawn(async move |_, cx: &mut AsyncApp| {
            if let Ok(Ok(tags)) = rx.await {
                let _ = dialog.update(cx, |dialog, cx| dialog.set_known_tags(tags, cx));
            }
        }));
    }

    /// Fetch the daemon's category list in the background, without blocking the poll.
    fn refresh_categories(&mut self, cx: &mut Context<Self>) {
        if self._category_load.is_some() {
            return;
        }
        let Some(bridge) = cx.try_global::<Bridge>() else {
            return;
        };
        let rx =
            bridge.call(move |client| async move { client.lock().await.list_categories().await });
        self._category_load = Some(cx.spawn(async move |view, cx| {
            let result = match rx.await {
                Ok(Ok(categories)) => Some(categories),
                _ => None,
            };
            let _ = view.update(cx, |screen, cx| {
                screen._category_load = None;
                if let Some(categories) = result {
                    screen.defined_categories = categories;
                    cx.notify();
                }
            });
        }));
    }

    /// The daemon-defined categories, available for the add dialog and sidebar.
    #[must_use]
    pub fn defined_categories(&self) -> &[rtbit_client::Category] {
        &self.defined_categories
    }

    /// Open a category dialog to create a new category (editable name).
    fn open_new_category_dialog(&mut self, cx: &mut Context<Self>) {
        if self.refuse_if_lost(cx) {
            return;
        }
        let dialog = cx.new(CategoryDialog::for_new);
        let events = cx.subscribe(&dialog, |screen, dialog, event, cx| match event {
            CategoryDialogEvent::Cancel => {
                screen.category_dialog = None;
                screen._category_events = None;
                cx.notify();
            }
            CategoryDialogEvent::Submit(body) => screen.send_category(dialog, body.clone(), cx),
        });
        self.category_dialog = Some(dialog);
        self._category_events = Some(events);
        cx.notify();
    }

    /// Open a category dialog to edit an existing category by name (from the sidebar).
    fn open_edit_category_dialog(&mut self, name: String, cx: &mut Context<Self>) {
        if self.refuse_if_lost(cx) {
            return;
        }
        let current = self
            .defined_categories
            .iter()
            .find(|c| c.name == name)
            .cloned();
        let dialog = cx.new(|cx| CategoryDialog::new(name, current.as_ref(), cx));
        let events = cx.subscribe(&dialog, |screen, dialog, event, cx| match event {
            CategoryDialogEvent::Cancel => {
                screen.category_dialog = None;
                screen._category_events = None;
                cx.notify();
            }
            CategoryDialogEvent::Submit(body) => screen.send_category(dialog, body.clone(), cx),
        });
        self.category_dialog = Some(dialog);
        self._category_events = Some(events);
        cx.notify();
    }

    /// Open a context menu for a category in the sidebar.
    fn open_category_menu(
        &mut self,
        name: String,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let screen = cx.entity();
        let edit_name = name.clone();
        let delete_name = name;
        let edit_me = screen.clone();
        let delete_me = screen;
        let menu = ContextMenu::build(position)
            .item(ContextMenuItem::action(
                "Edit\u{2026}".to_owned(),
                move |_, _, app| {
                    edit_me.update(app, |screen, cx| {
                        screen.open_edit_category_dialog(edit_name.clone(), cx);
                    });
                },
            ))
            .item(ContextMenuItem::action(
                "Delete".to_owned(),
                move |_, _, app| {
                    delete_me.update(app, |screen, cx| {
                        screen.delete_category(delete_name.clone(), cx);
                    });
                },
            ));
        self.menu = Some(cx.new(|_| menu));
        cx.notify();
    }

    /// Delete a category by name, then refresh the category list.
    fn delete_category(&mut self, name: String, cx: &mut Context<Self>) {
        if self.refuse_if_lost(cx) {
            return;
        }
        let Some(bridge) = cx.try_global::<Bridge>() else {
            self.action_error = Some("Not connected to a daemon.".to_owned());
            cx.notify();
            return;
        };
        let rx = bridge
            .call(move |client| async move { client.lock().await.delete_category(&name).await });
        self._action = Some(cx.spawn(async move |view, cx| {
            let reply = match rx.await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(err)) => Err(map_error(&err)),
                Err(_) => Err("request cancelled".to_owned()),
            };
            let _ = view.update(cx, |screen, cx| match reply {
                Ok(()) => {
                    screen.action_error = None;
                    screen.refresh_categories(cx);
                    cx.notify();
                }
                Err(message) => {
                    screen.action_error = Some(message);
                    cx.notify();
                }
            });
        }));
    }

    /// Set the sidebar status filter the table shows.
    pub fn set_filter(&mut self, filter: StatusFilter, cx: &mut Context<Self>) {
        self.filter = filter;
        self.prefs.status = (filter != StatusFilter::All).then(|| filter.label().to_owned());
        self.save_prefs();
        cx.notify();
    }

    fn set_category(&mut self, value: Option<String>, cx: &mut Context<Self>) {
        self.category_filter = value;
        self.save_filter_prefs();
        cx.notify();
    }
    fn set_tag(&mut self, value: Option<String>, cx: &mut Context<Self>) {
        self.tag_filter = value;
        self.save_filter_prefs();
        cx.notify();
    }
    fn set_tracker(&mut self, value: Option<String>, cx: &mut Context<Self>) {
        self.tracker_filter = value;
        self.save_filter_prefs();
        cx.notify();
    }
    fn save_filter_prefs(&mut self) {
        self.prefs.category = self.category_filter.clone();
        self.prefs.tag = self.tag_filter.clone();
        self.prefs.tracker = self.tracker_filter.clone();
        self.save_prefs();
    }

    /// Filter the table to names containing `query`, ignoring case.
    pub(crate) fn set_query(&mut self, query: String, cx: &mut Context<Self>) {
        self.query = query.to_lowercase();
        cx.notify();
    }

    /// Mark every visible row, so the next command acts on all of them.
    fn select_all(&mut self, cx: &mut Context<Self>) {
        self.marked = self.visible_rows().into_iter().map(row_id).collect();
        cx.notify();
    }

    /// Run a window command. The shortcut handlers and the shell's menu bar and toolbar all
    /// come through here. Dialog-opening and selection commands do nothing while the add
    /// dialog is open.
    pub fn run(&mut self, command: MainCommand, cx: &mut Context<Self>) {
        if self.add.is_some() && command != MainCommand::Refresh {
            return;
        }
        match command {
            MainCommand::Add => self.open_add(cx),
            MainCommand::Start => self.request(RowAction::Start, cx),
            MainCommand::Pause => self.request(RowAction::Pause, cx),
            MainCommand::Delete => self.request(RowAction::Delete, cx),
            MainCommand::SelectAll => self.select_all(cx),
            MainCommand::Refresh => self.refresh(cx),
        }
    }

    /// Open the add dialog for a magnet link, prefilled when the clipboard holds one.
    pub fn add_magnet(&mut self, cx: &mut Context<Self>) {
        self.open_magnet_add(false, cx);
    }

    /// The magnet text currently in the open add dialog, if any.
    #[cfg(test)]
    pub(crate) fn add_magnet_text(&self, cx: &gpui::App) -> Option<String> {
        self.add
            .as_ref()
            .map(|dialog| dialog.read(cx).magnet_text(cx))
    }

    /// Override the first torrent's state in the cached snapshot, for shell command tests.
    #[cfg(test)]
    pub(crate) fn set_first_torrent_state_for_test(&mut self, state: TorrentState) {
        if let Some(snapshot) = self.snapshot.value().cloned() {
            let mut snapshot = snapshot;
            if let Some(first) = snapshot.torrents.torrents.first_mut() {
                first.stats.get_or_insert_with(Default::default).state = Some(state);
            }
            self.snapshot = AsyncResource::ready(snapshot);
        }
    }

    /// Whether a command has something to act on: a selected or marked torrent.
    #[must_use]
    pub fn has_selection(&self) -> bool {
        !self.targets().is_empty()
    }

    /// Whether the delete confirmation is showing.
    #[must_use]
    pub fn delete_pending(&self) -> bool {
        self.delete_prompt
    }

    /// The filter box, drawn by the shell's toolbar.
    #[must_use]
    pub fn filter_box(&self) -> Entity<TextInput> {
        self.filter_input.clone()
    }

    /// Number of rows marked by Select all.
    #[must_use]
    pub fn marked_count(&self) -> usize {
        self.marked.len()
    }

    /// Torrents a command applies to: the marked rows, else the selected row.
    fn targets(&self) -> Vec<&Torrent> {
        if self.marked.is_empty() {
            return self.selected_torrent().into_iter().collect();
        }
        self.snapshot.value().map_or_else(Vec::new, |snapshot| {
            snapshot
                .torrents
                .torrents
                .iter()
                .filter(|torrent| self.marked.contains(&row_id(torrent)))
                .collect()
        })
    }

    /// Pause what is running and resume what is paused, for each target.
    fn toggle_pause(&mut self, cx: &mut Context<Self>) {
        let jobs: Vec<(u64, Job)> = self
            .targets()
            .into_iter()
            .filter_map(|torrent| {
                let paused = torrent.stats.as_ref().and_then(|stats| stats.state)
                    == Some(TorrentState::Paused);
                let action = if paused {
                    RowAction::Start
                } else {
                    RowAction::Pause
                };
                torrent.id.map(|id| (id, Job::Row(action)))
            })
            .collect();
        self.run_jobs(jobs, cx);
    }

    /// Pause every torrent that is not paused (the tray's Pause all).
    pub fn pause_all(&mut self, cx: &mut Context<Self>) {
        self.run_on_all(
            |state| state != Some(TorrentState::Paused),
            RowAction::Pause,
            cx,
        );
    }

    /// Resume every paused torrent (the tray's Resume all).
    pub fn resume_all(&mut self, cx: &mut Context<Self>) {
        self.run_on_all(
            |state| state == Some(TorrentState::Paused),
            RowAction::Start,
            cx,
        );
    }

    fn run_on_all(
        &mut self,
        pick: impl Fn(Option<TorrentState>) -> bool,
        action: RowAction,
        cx: &mut Context<Self>,
    ) {
        if self.refuse_if_lost(cx) {
            return;
        }
        let jobs: Vec<(u64, Job)> = self.snapshot.value().map_or_else(Vec::new, |snapshot| {
            snapshot
                .torrents
                .torrents
                .iter()
                .filter(|t| pick(t.stats.as_ref().and_then(|s| s.state)))
                .filter_map(|t| t.id.map(|id| (id, Job::Row(action))))
                .collect()
        });
        if !jobs.is_empty() {
            self.run_jobs(jobs, cx);
        }
    }

    /// Torrents that are running and not finished, for the confirm-on-quit prompt.
    #[must_use]
    pub fn active_downloads(&self) -> usize {
        self.snapshot.value().map_or(0, |snapshot| {
            snapshot
                .torrents
                .torrents
                .iter()
                .filter_map(|t| t.stats.as_ref())
                .filter(|s| s.state == Some(TorrentState::Live) && !s.finished)
                .count()
        })
    }

    /// Number of torrents in the last good snapshot, before filters.
    #[must_use]
    pub fn torrent_count(&self) -> usize {
        self.snapshot
            .value()
            .map_or_default(|snapshot| snapshot.torrents.torrents.len())
    }

    fn selected_torrent(&self) -> Option<&Torrent> {
        let selected = self.selected.as_deref()?;
        self.snapshot
            .value()?
            .torrents
            .torrents
            .iter()
            .find(|torrent| row_id(torrent) == selected)
    }

    /// Select a row and load its detail. A row with no daemon id clears the pane.
    fn select_row(&mut self, row: &str, cx: &mut Context<Self>) {
        self.selected = Some(row.to_owned());
        self.marked.clear();
        self.selection_anchor = Some(row.to_owned());
        self.detail_open = true;
        let id = self.selected_torrent().and_then(|torrent| torrent.id);
        self.detail.update(cx, |pane, cx| match id {
            Some(id) => pane.select_torrent(id, cx),
            None => pane.clear(cx),
        });
        self.push_live_stats(cx);
        cx.notify();
    }

    /// Move the keyboard cursor through the visible, sorted rows.
    fn move_selection(
        &mut self,
        movement: SelectionMovement,
        extend: bool,
        cx: &mut Context<Self>,
    ) {
        let rows = self
            .visible_rows()
            .into_iter()
            .map(row_id)
            .collect::<Vec<_>>();
        if rows.is_empty() {
            return;
        }
        let current = self
            .selected
            .as_ref()
            .and_then(|id| rows.iter().position(|row| row == id))
            .unwrap_or(0);
        let next = match movement {
            SelectionMovement::Previous => current.saturating_sub(1),
            SelectionMovement::Next => (current + 1).min(rows.len() - 1),
            SelectionMovement::First => 0,
            SelectionMovement::Last => rows.len() - 1,
        };
        let next_row = rows[next].clone();
        let anchor = if extend {
            self.selection_anchor
                .clone()
                .unwrap_or_else(|| rows[current].clone())
        } else {
            next_row.clone()
        };
        self.selected = Some(next_row.clone());
        self.selection_anchor = Some(anchor.clone());
        self.marked.clear();
        if extend {
            let anchor_index = rows.iter().position(|row| row == &anchor).unwrap_or(next);
            let (start, end) = if anchor_index <= next {
                (anchor_index, next)
            } else {
                (next, anchor_index)
            };
            self.marked.extend(rows[start..=end].iter().cloned());
        } else {
            self.marked.insert(next_row);
        }
        cx.notify();
    }

    fn open_detail(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected_torrent().and_then(|torrent| torrent.id) else {
            return;
        };
        self.detail_open = true;
        self.detail
            .update(cx, |pane, cx| pane.select_torrent(id, cx));
        cx.notify();
    }

    /// Whether Escape should close the detail pane: it is open, and no menu,
    /// dialog or delete prompt is waiting for Escape itself.
    fn escape_closes_detail(&self) -> bool {
        self.detail_open
            && !self.delete_prompt
            && self.menu.is_none()
            && self.add.is_none()
            && self.bulk_edit.is_none()
            && self.category_dialog.is_none()
            && self.torrent_edit.is_none()
            && self.limits_dialog.is_none()
    }

    /// A keyboard shortcut or palette entry for a context-menu command. Ignored while a
    /// dialog is open.
    pub(crate) fn shortcut_command(&mut self, command: MenuCommand, cx: &mut Context<Self>) {
        if self.add.is_some()
            || self.limits_dialog.is_some()
            || self.torrent_edit.is_some()
            || self.bulk_edit.is_some()
            || self.category_dialog.is_some()
        {
            return;
        }
        self.run_menu_command(command, cx);
    }

    /// Tell the screen whether the daemon runs on this computer.
    pub fn set_local_mode(&mut self, local: bool) {
        self.local_mode = local;
    }

    #[must_use]
    pub fn local_mode(&self) -> bool {
        self.local_mode
    }

    fn close_detail(&mut self, cx: &mut Context<Self>) {
        if self.detail_open {
            self.detail_open = false;
            cx.notify();
        }
    }

    fn handle_table_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let movement = match event.keystroke.key.as_str() {
            "up" => Some(SelectionMovement::Previous),
            "down" => Some(SelectionMovement::Next),
            "home" => Some(SelectionMovement::First),
            "end" => Some(SelectionMovement::Last),
            "return" => {
                self.open_detail(cx);
                return true;
            }
            "escape" => {
                self.close_detail(cx);
                return true;
            }
            _ => return false,
        };
        self.move_selection(movement.unwrap(), event.keystroke.modifiers.shift, cx);
        true
    }

    /// Ask for a fresh snapshot now, in addition to the poll.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        if !cx.has_global::<Bridge>() {
            return;
        }
        self._load = Some(Bridge::load(self, cx, snapshot_of, fetch_snapshot));
    }

    pub(crate) fn on_poll_health_cb(screen: &mut Self, health: PollHealth, cx: &mut Context<Self>) {
        screen.on_poll_health(health, cx);
    }

    /// Start the poll once a bridge is installed. Idempotent. The shell calls it on
    /// sign-in, so the status bar is live even when the app opens on Settings or RSS.
    pub(crate) fn ensure_polling(&mut self, cx: &mut Context<Self>) {
        if self._poller.is_none() && cx.has_global::<Bridge>() {
            self._poller = Some(Bridge::poll_snapshot(
                cx,
                snapshot_of,
                Self::on_poll_health_cb,
            ));
        }
    }

    /// Push each newly resolved snapshot to the status bar once.
    fn apply_to_status(&mut self, cx: &mut Context<Self>) {
        let generation = self.snapshot.generation();
        if generation == self.applied_generation {
            return;
        }
        self.applied_generation = generation;
        if let Some(snapshot) = self.snapshot.ready_value().cloned() {
            let status = self.status.clone();
            status.update(cx, |bar, cx| bar.apply_snapshot(&snapshot, cx));
            // Desktop notifications (WI-5547), local and remote alike: diff each poll.
            if cx.has_global::<crate::notify::Notifier>() {
                let settings = crate::screens::desktop_settings::prefs(cx);
                let notifier = cx.global_mut::<crate::notify::Notifier>();
                let events = notifier.diff.observe(&snapshot.torrents.torrents);
                notifier.send(events, &settings);
            }
        }
        self.push_live_stats(cx);
    }

    /// Hand the selected row's live stats to the detail pane: the detail
    /// route carries metadata only, so General reads state and transfer
    /// counters from the poll.
    fn push_live_stats(&mut self, cx: &mut Context<Self>) {
        let stats = self
            .selected_torrent()
            .and_then(|torrent| torrent.stats.clone());
        self.detail
            .update(cx, |pane, cx| pane.set_live_stats(stats, cx));
    }

    /// Right click on `row` at `position`. A row outside the marked set becomes the selection
    /// first; a row inside it keeps the whole marked set.
    fn open_menu_at_row(&mut self, row: &str, position: Point<Pixels>, cx: &mut Context<Self>) {
        if self.add.is_some() {
            return;
        }
        if !self.marked.contains(row) {
            self.select_row(row, cx);
        }
        self.open_menu(position, cx);
    }

    /// Shift+F10 or the Menu key: open the menu beside the selected row.
    fn open_menu_for_selection(&mut self, cx: &mut Context<Self>) {
        let geometry = self.table_geometry.get();
        let index = self.selected.as_deref().and_then(|selected| {
            self.visible_rows()
                .iter()
                .position(|torrent| row_id(torrent) == selected)
        });
        let Some(index) = index else {
            self.action_error = Some("Select a torrent first.".to_owned());
            cx.notify();
            return;
        };
        let position = geometry.row_origin(index);
        self.open_menu(position, cx);
    }

    /// Build the menu for the current targets. Items that cannot apply are disabled.
    fn open_menu(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let targets = self.targets();
        let available = MenuAvailability::of(&targets);
        let categories = category_names(self.snapshot.value().map(|s| &s.torrents.torrents[..]));
        let screen = cx.entity();
        let item = |label: &str, enabled: bool, command: MenuCommand| {
            let screen = screen.clone();
            ContextMenuItem::action(label.to_owned(), move |_, _, app| {
                run_menu_command(&screen, app, command.clone());
            })
            .disabled(!enabled)
        };
        let mut category_items = vec![item(
            "No category",
            available.category,
            MenuCommand::SetCategory(None),
        )];
        category_items.extend(categories.into_iter().map(|name| {
            item(
                &name.clone(),
                available.category,
                MenuCommand::SetCategory(Some(name)),
            )
        }));
        let toggle = |label: &str, toggle: TorrentToggle, shortcut: Option<&str>| {
            let screen = screen.clone();
            let mut entry = ContextMenuItem::checkbox(
                label.to_owned(),
                toggle_checked(&targets, toggle),
                move |_, _, _, app| {
                    run_menu_command(&screen, app, MenuCommand::Toggle(toggle));
                },
            )
            .disabled(!available.any);
            if let Some(shortcut) = shortcut {
                entry = entry.shortcut(shortcut.to_owned());
            }
            entry
        };
        let keyed = |label: &str, enabled: bool, command: MenuCommand, shortcut: &str| {
            item(label, enabled, command).shortcut(shortcut.to_owned())
        };
        let queue_items = vec![
            keyed(
                "Move to top",
                available.any,
                MenuCommand::Queue(QueueMove::Top),
                shortcut::QUEUE_TOP,
            ),
            keyed(
                "Move up",
                available.any,
                MenuCommand::Queue(QueueMove::Up),
                shortcut::QUEUE_UP,
            ),
            keyed(
                "Move down",
                available.any,
                MenuCommand::Queue(QueueMove::Down),
                shortcut::QUEUE_DOWN,
            ),
            keyed(
                "Move to bottom",
                available.any,
                MenuCommand::Queue(QueueMove::Bottom),
                shortcut::QUEUE_BOTTOM,
            ),
        ];
        let menu = ContextMenu::build(position)
            .item(item("Start", available.start, MenuCommand::Start))
            .item(item("Stop", available.stop, MenuCommand::Stop))
            .item(toggle(
                "Force start",
                TorrentToggle::ForceStart,
                Some(shortcut::FORCE_START),
            ))
            .item(item(
                "Force recheck",
                available.recheck,
                MenuCommand::Recheck,
            ))
            .item(keyed(
                "Force reannounce",
                available.any,
                MenuCommand::Reannounce,
                shortcut::REANNOUNCE,
            ))
            .item(ContextMenuItem::submenu("Queue", queue_items).disabled(!available.any))
            .separator()
            .item(toggle(
                "Sequential download",
                TorrentToggle::Sequential,
                Some(shortcut::SEQUENTIAL),
            ))
            .item(toggle(
                "First and last pieces first",
                TorrentToggle::FirstLastPiece,
                Some(shortcut::FIRST_LAST),
            ))
            .item(toggle("Super seeding", TorrentToggle::SuperSeeding, None))
            .item(keyed(
                "Limits…",
                available.any,
                MenuCommand::Limits,
                shortcut::LIMITS,
            ))
            .separator()
            .item(
                ContextMenuItem::submenu("Set category", category_items)
                    .disabled(!available.category),
            )
            .item(item(
                "Edit category and tags…",
                !targets.is_empty(),
                MenuCommand::BulkEdit,
            ))
            .item(item(
                "Category share limits…",
                targets.first().is_some_and(|t| t.category.is_some()),
                MenuCommand::CategoryLimits,
            ))
            .item(item(
                "Set location…",
                available.any,
                MenuCommand::SetLocation,
            ))
            .item(item("Rename…", available.edit, MenuCommand::Rename))
            .separator()
            .item(item(
                "Copy magnet link",
                available.copy,
                MenuCommand::CopyMagnet,
            ))
            .item(item("Copy name", available.copy, MenuCommand::CopyName))
            .item(keyed(
                "Copy info hash",
                available.copy,
                MenuCommand::CopyInfoHash,
                shortcut::COPY_HASH,
            ))
            .item(keyed(
                "Export .torrent…",
                available.any,
                MenuCommand::ExportTorrent,
                shortcut::EXPORT,
            ))
            .item(keyed(
                "Open containing folder",
                available.copy && self.local_mode,
                MenuCommand::OpenFolder,
                shortcut::OPEN_FOLDER,
            ))
            .separator()
            .item(item("Delete…", available.delete, MenuCommand::Delete));
        self.menu = Some(cx.new(|_| menu));
        cx.notify();
    }

    /// Run a context-menu command on the whole selection.
    pub(crate) fn run_menu_command(&mut self, command: MenuCommand, cx: &mut Context<Self>) {
        self.menu = None;
        match command {
            MenuCommand::Limits => self.open_limits_dialog(cx),
            MenuCommand::OpenFolder => self.open_folders(cx),
            MenuCommand::ExportTorrent => self.export_torrents(cx),
            MenuCommand::BulkEdit => self.open_bulk_edit(cx),
            MenuCommand::CategoryLimits => self.open_category_dialog(cx),
            MenuCommand::SetLocation => self.open_torrent_edit(TorrentEditKind::Location, cx),
            MenuCommand::Rename => self.open_torrent_edit(TorrentEditKind::Name, cx),
            MenuCommand::Delete => self.request(RowAction::Delete, cx),
            MenuCommand::CopyMagnet | MenuCommand::CopyName | MenuCommand::CopyInfoHash => {
                let text = copy_text(&self.targets(), &command);
                match text {
                    Some(text) => {
                        cx.write_clipboard(
                            gpui::ClipboardKind::Standard,
                            ClipboardItem::new_string(text),
                        );
                        self.action_error = None;
                        ToastStack::push(
                            Toast::new("copied", "Copied to clipboard.")
                                .intent(MessageIntent::Success),
                            cx,
                        );
                    }
                    None => self.action_error = Some("Select a torrent first.".to_owned()),
                }
                cx.notify();
            }
            command => {
                if self.refuse_if_lost(cx) {
                    return;
                }
                let jobs = menu_jobs(&self.targets(), &command);
                self.run_jobs(jobs, cx);
            }
        }
    }

    fn open_torrent_edit(&mut self, kind: TorrentEditKind, cx: &mut Context<Self>) {
        let Some(target) = self.targets().first().copied() else {
            self.action_error = Some("Select a torrent first.".to_owned());
            cx.notify();
            return;
        };
        let initial = match kind {
            TorrentEditKind::Location => target.output_folder.clone(),
            TorrentEditKind::Name => torrent_name(target),
        };
        let dialog = cx.new(|cx| TorrentEditDialog::new(kind, initial, cx));
        let events = cx.subscribe(&dialog, move |screen, dialog, event, cx| match event {
            TorrentEditDialogEvent::Cancel => {
                screen.torrent_edit = None;
                screen._torrent_edit_events = None;
                cx.notify();
            }
            TorrentEditDialogEvent::Submit(value) => {
                screen.send_torrent_edit(dialog.clone(), kind, value.clone(), cx);
            }
        });
        self.torrent_edit = Some(dialog);
        self._torrent_edit_events = Some(events);
        cx.notify();
    }

    fn send_torrent_edit(
        &mut self,
        dialog: Entity<TorrentEditDialog>,
        kind: TorrentEditKind,
        value: String,
        cx: &mut Context<Self>,
    ) {
        // Set location moves every target; rename changes only the first.
        let ids: Vec<u64> = match kind {
            TorrentEditKind::Location => self.targets().iter().filter_map(|t| t.id).collect(),
            TorrentEditKind::Name => self
                .targets()
                .first()
                .and_then(|t| t.id)
                .into_iter()
                .collect(),
        };
        if ids.is_empty() {
            dialog.update(cx, |dialog, cx| {
                dialog.set_error("This torrent has no daemon id.".to_owned(), cx)
            });
            return;
        }
        let Some(bridge) = cx.try_global::<Bridge>() else {
            dialog.update(cx, |dialog, cx| {
                dialog.set_error("Not connected to a daemon.".to_owned(), cx)
            });
            return;
        };
        let rx = bridge.call(move |client| async move {
            let mut client = client.lock().await;
            for id in ids {
                match kind {
                    TorrentEditKind::Location => client.set_torrent_location(id, &value).await?,
                    TorrentEditKind::Name => client.rename_torrent(id, &value).await?,
                }
            }
            Ok(())
        });
        self._action = Some(cx.spawn(async move |view, cx| {
            let reply = match rx.await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => Err(map_error(&error)),
                Err(_) => Err("request cancelled".to_owned()),
            };
            let _ = view.update(cx, |screen, cx| match reply {
                Ok(()) => {
                    screen.torrent_edit = None;
                    screen._torrent_edit_events = None;
                    screen.refresh(cx);
                }
                Err(error) => dialog.update(cx, |dialog, cx| dialog.set_error(error, cx)),
            });
        }));
    }

    /// Load the first target's speed and share limits, then open the Limits dialog for
    /// every target.
    fn open_limits_dialog(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<u64> = self.targets().iter().filter_map(|t| t.id).collect();
        let Some(&first) = ids.first() else {
            self.action_error = Some("Select a torrent first.".to_owned());
            cx.notify();
            return;
        };
        if self.refuse_if_lost(cx) {
            return;
        }
        let Some(bridge) = cx.try_global::<Bridge>() else {
            self.action_error = Some("Not connected to a daemon.".to_owned());
            cx.notify();
            return;
        };
        let rx = bridge.call(move |client| async move {
            let mut client = client.lock().await;
            let rate = client.torrent_rate_limits(first).await?;
            let share = client.torrent_share_limits(first).await?;
            Ok(TorrentLimits { rate, share })
        });
        self._action = Some(cx.spawn(async move |view, cx| {
            // A daemon without the read endpoints still gets an empty dialog.
            let current = rx.await.ok().and_then(Result::ok);
            let _ = view.update(cx, |screen, cx| {
                let count = ids.len();
                let dialog = cx.new(|cx| LimitsDialog::new(count, current, cx));
                let events = cx.subscribe(&dialog, move |screen, _, event, cx| match event {
                    LimitsDialogEvent::Cancel => {
                        screen.limits_dialog = None;
                        screen._limits_events = None;
                        cx.notify();
                    }
                    LimitsDialogEvent::Submit(limits) => {
                        screen.limits_dialog = None;
                        screen._limits_events = None;
                        let jobs = ids.iter().map(|&id| (id, Job::Limits(*limits))).collect();
                        screen.run_jobs(jobs, cx);
                    }
                });
                screen.limits_dialog = Some(dialog);
                screen._limits_events = Some(events);
                cx.notify();
            });
        }));
    }

    /// Open each target's download folder in the file manager. Local engine only: a
    /// remote daemon's paths do not exist on this computer.
    fn open_folders(&mut self, cx: &mut Context<Self>) {
        if !self.local_mode {
            self.action_error =
                Some("Open containing folder works only with the local engine.".to_owned());
            cx.notify();
            return;
        }
        let folders = distinct_folders(&self.targets());
        if folders.is_empty() {
            self.action_error = Some("Select a torrent first.".to_owned());
            cx.notify();
            return;
        }
        for folder in folders {
            cx.open_with_system(std::path::Path::new(&folder));
        }
    }

    /// Ask for a folder, then save each target's `.torrent` file into it.
    fn export_torrents(&mut self, cx: &mut Context<Self>) {
        let targets: Vec<(u64, String)> = self
            .targets()
            .iter()
            .filter_map(|t| t.id.map(|id| (id, export_file_name(t))))
            .collect();
        if targets.is_empty() {
            self.action_error = Some("Select a torrent first.".to_owned());
            cx.notify();
            return;
        }
        if self.refuse_if_lost(cx) {
            return;
        }
        let picked = cx.prompt_for_paths(gpui::PathPromptOptions {
            starting_directory: None,
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Export here".into()),
        });
        self._action = Some(
            cx.spawn(async move |view: WeakEntity<Self>, cx: &mut AsyncApp| {
                let Ok(Ok(Some(paths))) = picked.await else {
                    return;
                };
                let Some(dir) = paths.into_iter().next() else {
                    return;
                };
                let _ = view.update(cx, |screen, cx| screen.export_into(dir, targets, cx));
            }),
        );
    }

    /// Fetch each `.torrent` file from the daemon and write it into `dir`.
    fn export_into(&mut self, dir: PathBuf, targets: Vec<(u64, String)>, cx: &mut Context<Self>) {
        let Some(bridge) = cx.try_global::<Bridge>() else {
            self.action_error = Some("Not connected to a daemon.".to_owned());
            cx.notify();
            return;
        };
        let count = targets.len();
        let rx = bridge.call(move |client| async move {
            let mut client = client.lock().await;
            for (id, name) in targets {
                let bytes = client.torrent_file(id).await?;
                std::fs::write(dir.join(name), bytes).map_err(|error| {
                    rtbit_client::Error::Unreachable(format!("could not save: {error}"))
                })?;
            }
            Ok(())
        });
        self._action = Some(
            cx.spawn(async move |view: WeakEntity<Self>, cx: &mut AsyncApp| {
                let reply = match rx.await {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(error)) => Err(map_error(&error)),
                    Err(_) => Err("request cancelled".to_owned()),
                };
                let _ = view.update(cx, |screen, cx| {
                    match reply {
                        Ok(()) => {
                            screen.action_error = None;
                            let text = if count == 1 {
                                "Exported 1 torrent file.".to_owned()
                            } else {
                                format!("Exported {count} torrent files.")
                            };
                            ToastStack::push(
                                Toast::new("exported", text).intent(MessageIntent::Success),
                                cx,
                            );
                        }
                        Err(message) => screen.action_error = Some(message),
                    }
                    cx.notify();
                });
            }),
        );
    }

    /// Load the first target's category from the daemon, then open its share-limit editor.
    fn open_category_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(name) = self.targets().first().and_then(|t| t.category.clone()) else {
            self.action_error = Some("Select a torrent that has a category first.".to_owned());
            cx.notify();
            return;
        };
        let Some(bridge) = cx.try_global::<Bridge>() else {
            self.action_error = Some("Not connected to a daemon.".to_owned());
            cx.notify();
            return;
        };
        let rx =
            bridge.call(move |client| async move { client.lock().await.list_categories().await });
        self._action = Some(cx.spawn(async move |view, cx| {
            let result = match rx.await {
                Ok(result) => result,
                Err(_) => Err(rtbit_client::Error::Unreachable(
                    "request cancelled".to_owned(),
                )),
            };
            let _ = view.update(cx, |screen, cx| match result {
                Ok(categories) => {
                    let current = categories.iter().find(|c| c.name == name).cloned();
                    let dialog = cx.new(|cx| CategoryDialog::new(name, current.as_ref(), cx));
                    let events = cx.subscribe(&dialog, |screen, dialog, event, cx| match event {
                        CategoryDialogEvent::Cancel => {
                            screen.category_dialog = None;
                            screen._category_events = None;
                            cx.notify();
                        }
                        CategoryDialogEvent::Submit(body) => {
                            screen.send_category(dialog, body.clone(), cx)
                        }
                    });
                    screen.category_dialog = Some(dialog);
                    screen._category_events = Some(events);
                    cx.notify();
                }
                Err(error) => {
                    screen.action_error = Some(map_error(&error));
                    cx.notify();
                }
            });
        }));
    }

    fn send_category(
        &mut self,
        dialog: Entity<CategoryDialog>,
        body: rtbit_client::CategoryBody,
        cx: &mut Context<Self>,
    ) {
        let Some(bridge) = cx.try_global::<Bridge>() else {
            dialog.update(cx, |d, cx| {
                d.set_error("Not connected to a daemon.".to_owned(), cx)
            });
            return;
        };
        let rx = bridge
            .call(move |client| async move { client.lock().await.save_category(&body).await });
        self._action = Some(cx.spawn(async move |view, cx| {
            let result = match rx.await {
                Ok(result) => result,
                Err(_) => Err(rtbit_client::Error::Unreachable(
                    "request cancelled".to_owned(),
                )),
            };
            let _ = view.update(cx, |screen, cx| match result {
                Ok(()) => {
                    screen.category_dialog = None;
                    screen._category_events = None;
                    screen.action_error = None;
                    screen.refresh_categories(cx);
                    cx.notify();
                }
                Err(error) => dialog.update(cx, |d, cx| d.set_error(map_error(&error), cx)),
            });
        }));
    }

    fn open_bulk_edit(&mut self, cx: &mut Context<Self>) {
        let count = self.targets().len();
        if count == 0 {
            self.action_error = Some("Select a torrent first.".to_owned());
            cx.notify();
            return;
        }
        let categories = category_names(self.snapshot.value().map(|s| &s.torrents.torrents[..]));
        let dialog = cx.new(|cx| BulkEditDialog::new(count, categories, cx));
        let events = cx.subscribe(&dialog, |screen, _, event, cx| match event {
            BulkEditDialogEvent::Cancel => {
                screen.bulk_edit = None;
                screen._bulk_edit_events = None;
                cx.notify();
            }
            BulkEditDialogEvent::Submit(request) => screen.send_bulk_edit(request.clone(), cx),
        });
        self.bulk_edit = Some(dialog);
        self._bulk_edit_events = Some(events);
        cx.notify();
    }

    fn send_bulk_edit(&mut self, request: BulkEditRequest, cx: &mut Context<Self>) {
        let targets = self
            .targets()
            .into_iter()
            .filter_map(|torrent| torrent.id.map(|id| (id, torrent.name.clone())))
            .collect::<Vec<_>>();
        let ids = targets.iter().map(|(id, _)| *id).collect::<Vec<_>>();
        let names = targets
            .into_iter()
            .collect::<std::collections::HashMap<_, _>>();
        let Some(bridge) = cx.try_global::<Bridge>() else {
            self.action_error = Some("Not connected to a daemon.".to_owned());
            cx.notify();
            return;
        };
        self.bulk_edit = None;
        self._bulk_edit_events = None;
        let rx = bridge.call(move |client| async move {
            let mut client = client.lock().await;
            let mut failures = Vec::new();
            if let Some(category) = request.category.as_ref() {
                failures.extend(
                    client
                        .set_torrents_category(&ids, category.as_deref())
                        .await?
                        .failures,
                );
            }
            if !request.add_tags.is_empty() {
                failures.extend(
                    client
                        .add_torrents_tags(&ids, &request.add_tags)
                        .await?
                        .failures,
                );
            }
            if !request.remove_tags.is_empty() {
                failures.extend(
                    client
                        .remove_torrents_tags(&ids, &request.remove_tags)
                        .await?
                        .failures,
                );
            }
            Ok(failures)
        });
        self._action = Some(cx.spawn(async move |view, cx| {
            let result = match rx.await {
                Ok(result) => result,
                Err(_) => Err(rtbit_client::Error::Unreachable(
                    "request cancelled".to_owned(),
                )),
            };
            let _ = view.update(cx, |screen, cx| match result {
                Ok(failures) if failures.is_empty() => {
                    screen.action_error = None;
                    screen.refresh(cx);
                }
                Ok(failures) => {
                    screen.action_error = Some(
                        failures
                            .into_iter()
                            .map(|failure| {
                                let name = names
                                    .get(&failure.id)
                                    .and_then(|name| name.as_deref())
                                    .unwrap_or("unnamed torrent");
                                format!("{name}: {}", failure.error)
                            })
                            .collect::<Vec<_>>()
                            .join("; "),
                    );
                    cx.notify();
                }
                Err(error) => {
                    screen.action_error = Some(map_error(&error));
                    cx.notify();
                }
            });
        }));
    }

    /// Run a toolbar or menu command. Delete asks first.
    fn request(&mut self, action: RowAction, cx: &mut Context<Self>) {
        self.menu = None;
        if self.refuse_if_lost(cx) {
            return;
        }
        if self.targets().is_empty() {
            self.action_error = Some("Select a torrent first.".to_owned());
            cx.notify();
            return;
        }
        if action != RowAction::Delete {
            self.act(action, cx);
            return;
        }
        self.delete_with_files = false;
        self.delete_prompt = true;
        cx.notify();
    }

    /// Send one row command for every target, then refresh the table.
    fn act(&mut self, action: RowAction, cx: &mut Context<Self>) {
        let jobs = self
            .targets()
            .into_iter()
            .filter_map(|torrent| torrent.id.map(|id| (id, Job::Row(action))))
            .collect();
        self.run_jobs(jobs, cx);
    }

    /// Send row commands to the daemon in order, then refresh the table.
    fn run_jobs(&mut self, jobs: Vec<(u64, Job)>, cx: &mut Context<Self>) {
        self.menu = None;
        self.delete_prompt = false;
        if jobs.is_empty() {
            self.action_error = Some("Select a torrent first.".to_owned());
            cx.notify();
            return;
        }
        if !cx.has_global::<Bridge>() {
            self.action_error = Some("Not connected to a daemon.".to_owned());
            cx.notify();
            return;
        }
        let deleting = jobs
            .iter()
            .any(|(_, job)| *job == Job::Row(RowAction::Delete) || *job == Job::Forget);
        let rx = cx.global::<Bridge>().call(move |client| async move {
            let mut client = client.lock().await;
            for (id, job) in jobs {
                let sent = match job {
                    Job::Row(RowAction::Start) => client.start_torrent(id).await,
                    Job::Row(RowAction::Pause) => client.pause_torrent(id).await,
                    Job::Row(RowAction::Delete) => client.delete_torrent(id).await,
                    Job::Forget => client.forget_torrent(id).await,
                    Job::Recheck => client.recheck_torrent(id).await,
                    Job::Category(category) => {
                        client.set_torrent_category(id, category.as_deref()).await
                    }
                    Job::Toggle(toggle, enabled) => {
                        client.set_torrent_toggle(id, toggle, enabled).await
                    }
                    Job::Reannounce => client.reannounce_torrent(id).await,
                    Job::Queue(movement) => client.move_in_queue(id, movement).await,
                    Job::Limits(limits) => {
                        match client
                            .set_torrent_rate_limits(
                                id,
                                limits.rate.download_bps,
                                limits.rate.upload_bps,
                            )
                            .await
                        {
                            Ok(()) => client.set_torrent_share_limits(id, &limits.share).await,
                            Err(error) => Err(error),
                        }
                    }
                };
                sent?;
            }
            Ok(())
        });
        self._action = Some(
            cx.spawn(async move |view: WeakEntity<Self>, cx: &mut AsyncApp| {
                let reply = match rx.await {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(err)) => Err(map_error(&err)),
                    Err(_) => Err("request cancelled".to_owned()),
                };
                let _ = view.update(cx, |screen, cx| match reply {
                    Ok(()) => {
                        screen.action_error = None;
                        if deleting {
                            screen.selected = None;
                            screen.marked.clear();
                            screen.detail.update(cx, |pane, cx| pane.clear(cx));
                        }
                        screen.refresh(cx);
                    }
                    Err(message) => {
                        screen.action_error = Some(message);
                        cx.notify();
                    }
                });
            }),
        );
    }

    fn sort_by(&mut self, column: &str, direction: DataSortDirection, cx: &mut Context<Self>) {
        self.sort = Some((column.to_owned(), direction));
        self.prefs.sort = Some((
            column.to_owned(),
            matches!(direction, DataSortDirection::Ascending),
        ));
        self.save_prefs();
        cx.notify();
    }

    /// Remember a column width (clamped to the minimum) and persist it.
    pub(crate) fn set_column_width(&mut self, column: &str, width: f32, cx: &mut Context<Self>) {
        let width = width.max(crate::table_prefs::MIN_COLUMN_WIDTH);
        self.prefs.widths.insert(column.to_owned(), width);
        self.save_prefs();
        cx.notify();
    }

    fn column_width(&self, column: &str, default: f32) -> f32 {
        self.prefs.widths.get(column).copied().unwrap_or(default)
    }

    fn save_prefs(&self) {
        if let Some(path) = &self.prefs_path {
            let _ = self.prefs.save(path);
        }
    }

    /// Rows for the table: filtered by the sidebar status, then sorted by the column.
    fn visible_rows(&self) -> Vec<&Torrent> {
        let Some(snapshot) = self.snapshot.value() else {
            return Vec::new();
        };
        let mut rows: Vec<&Torrent> = snapshot
            .torrents
            .torrents
            .iter()
            .filter(|torrent| matches_filter(self.filter, torrent))
            .filter(|torrent| {
                self.category_filter
                    .as_deref()
                    .is_none_or(|v| torrent.category.as_deref() == Some(v))
            })
            .filter(|torrent| {
                self.tag_filter.as_deref().is_none_or(|v| {
                    torrent
                        .tags
                        .as_ref()
                        .is_some_and(|tags| tags.iter().any(|tag| tag == v))
                })
            })
            .filter(|torrent| {
                self.tracker_filter.as_deref().is_none_or(|v| {
                    torrent.trackers.as_ref().is_some_and(|urls| {
                        urls.iter()
                            .any(|url| tracker_host(url).as_deref() == Some(v))
                    })
                })
            })
            .filter(|torrent| {
                self.query.is_empty() || torrent_name(torrent).to_lowercase().contains(&self.query)
            })
            .collect();
        if let Some((column, direction)) = &self.sort {
            rows.sort_by(|a, b| {
                let order = column_order(column, a, b);
                match direction {
                    DataSortDirection::Ascending => order,
                    DataSortDirection::Descending => order.reverse(),
                }
            });
        }
        rows
    }

    /// Whether column `id` is shown: the user's choice, else the default.
    pub(crate) fn column_visible(&self, id: &str) -> bool {
        COLUMNS
            .iter()
            .find(|spec| spec.id == id)
            .is_some_and(|spec| {
                !spec.optional
                    || self
                        .prefs
                        .columns
                        .get(id)
                        .copied()
                        .unwrap_or(spec.default_visible)
            })
    }

    /// The columns the table shows, in display order.
    fn visible_columns(&self) -> Vec<&'static ColumnSpec> {
        COLUMNS
            .iter()
            .filter(|spec| self.column_visible(spec.id))
            .collect()
    }

    /// Show or hide an optional column and persist the choice.
    pub(crate) fn set_column_visible(&mut self, id: &str, visible: bool, cx: &mut Context<Self>) {
        let Some(spec) = COLUMNS.iter().find(|spec| spec.id == id) else {
            return;
        };
        if !spec.optional {
            return;
        }
        if visible == spec.default_visible {
            self.prefs.columns.remove(id);
        } else {
            self.prefs.columns.insert(id.to_owned(), visible);
        }
        self.save_prefs();
        cx.notify();
    }

    /// Right click on the header: a checklist of the optional columns.
    fn open_column_menu(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        if self.add.is_some() {
            return;
        }
        let screen = cx.entity();
        let mut menu = ContextMenu::build(position);
        for spec in COLUMNS.iter().filter(|spec| spec.optional) {
            let screen = screen.clone();
            let shown = self.column_visible(spec.id);
            let id = spec.id;
            menu = menu.item(ContextMenuItem::checkbox(
                spec.title,
                shown,
                move |_, _, _, app| {
                    screen.update(app, |screen, cx| {
                        screen.set_column_visible(id, !shown, cx);
                        screen.menu = None;
                    });
                },
            ));
        }
        let reset = screen.clone();
        menu = menu.separator().item(ContextMenuItem::action(
            "Reset columns",
            move |_, _, app| {
                reset.update(app, |screen, cx| {
                    screen.prefs.columns.clear();
                    screen.save_prefs();
                    screen.menu = None;
                    cx.notify();
                });
            },
        ));
        self.menu = Some(cx.new(|_| menu));
        cx.notify();
    }

    fn table(&self, me: &Entity<Self>) -> DataTable {
        let specs = self.visible_columns();
        let columns = specs.iter().map(|spec| {
            DataColumn::new(spec.id, spec.title)
                .width(self.column_width(spec.id, spec.width))
                .align(spec.align)
                .sortable(true)
                .fill(spec.id == "name")
        });
        let rows = self.visible_rows().into_iter().map(|torrent| {
            DataRow::new(
                row_id(torrent),
                specs
                    .iter()
                    .map(|spec| cell(spec, torrent))
                    .collect::<Vec<_>>(),
            )
        });

        let select_me = me.clone();
        let click_me = me.clone();
        let sort_me = me.clone();
        let menu_me = me.clone();
        let resize_me = me.clone();
        let header_me = me.clone();
        let mut table = DataTable::new()
            .id("torrent-table")
            .borderless(true)
            .fill_height(true)
            .compact(true)
            .striped(true)
            .empty_message(NO_TORRENTS)
            .columns(columns)
            .rows(rows)
            .on_row_select(move |id: SharedString, _, app| {
                let id = id.to_string();
                select_me.update(app, |screen, cx| screen.select_row(&id, cx));
            })
            .on_row_click(move |id: SharedString, _, _, app| {
                let id = id.to_string();
                click_me.update(app, |screen, cx| screen.select_row(&id, cx));
            })
            .on_row_context_menu(move |id: SharedString, event, _, app| {
                let id = id.to_string();
                let position = event.position;
                menu_me.update(app, |screen, cx| screen.open_menu_at_row(&id, position, cx));
            })
            .on_column_resize(move |column: SharedString, width, _, app| {
                resize_me.update(app, |screen, cx| {
                    screen.set_column_width(&column, width, cx)
                });
            })
            .on_sort(move |column: SharedString, direction, _, _, app| {
                let column = column.to_string();
                sort_me.update(app, |screen, cx| screen.sort_by(&column, direction, cx));
            })
            .on_header_context_menu(move |position, _, app| {
                header_me.update(app, |screen, cx| screen.open_column_menu(position, cx));
            });
        if let Some((column, direction)) = &self.sort {
            table = table.sort(column.clone(), *direction);
        }
        if let Some(selected) = &self.selected {
            table = table.selected(selected.clone());
        }
        if !self.marked.is_empty() {
            table = table.selected_ids(self.marked.iter().cloned());
        }
        table
    }

    /// The current status filter.
    #[must_use]
    pub fn filter(&self) -> StatusFilter {
        self.filter
    }

    /// The filter groups for the shell's sidebar: STATUS with live counts, then CATEGORIES,
    /// TAGS and TRACKERS when the torrents have any. Clicking a selected entry clears it.
    pub fn sidebar_sections(&self, me: &Entity<Self>, cx: &App) -> Vec<AnyElement> {
        let colors = &cx.theme().colors;
        let rows = self
            .snapshot
            .value()
            .map(|s| &s.torrents.torrents[..])
            .unwrap_or(&[]);
        let mut out = vec![section_caption("Status", colors).into_any_element()];
        for status in StatusFilter::ALL {
            let target = me.clone();
            let count = rows
                .iter()
                .filter(|torrent| matches_filter(status, torrent))
                .count();
            out.push(
                SideItem::new(format!("status-{}", status.label()), status.label())
                    .icon(status_icon(status))
                    .count(count)
                    .active(self.filter == status)
                    .on_click(move |_, _, cx| {
                        target.update(cx, |screen, cx| screen.set_filter(status, cx));
                    })
                    .render(cx),
            );
        }

        let count_by = |values: Vec<String>| {
            let mut counted: Vec<(String, usize)> = Vec::new();
            let mut values = values;
            values.sort();
            for value in values {
                match counted.last_mut() {
                    Some((last, n)) if *last == value => *n += 1,
                    _ => counted.push((value, 1)),
                }
            }
            counted
        };
        let mut categories = count_by(
            rows.iter()
                .filter_map(|t| t.category.clone())
                .filter(|v| !v.is_empty())
                .collect(),
        );
        for defined in &self.defined_categories {
            if !categories.iter().any(|(name, _)| name == &defined.name) {
                categories.push((defined.name.clone(), 0));
            }
        }
        categories.sort_by(|a, b| a.0.cmp(&b.0));
        let tags = count_by(
            rows.iter()
                .flat_map(|t| {
                    let mut tags = t.tags.clone().unwrap_or_default();
                    tags.sort();
                    tags.dedup();
                    tags
                })
                .collect(),
        );
        let trackers = count_by(
            rows.iter()
                .flat_map(|torrent| {
                    let mut hosts: Vec<String> = torrent
                        .trackers
                        .clone()
                        .unwrap_or_default()
                        .iter()
                        .filter_map(|url| tracker_host(url))
                        .collect();
                    hosts.sort();
                    hosts.dedup();
                    hosts
                })
                .collect(),
        );

        // Categories section: always shown when defined_categories is non-empty,
        // with "+ New category" and per-category right-click context menu.
        if !categories.is_empty() || !self.defined_categories.is_empty() {
            out.push(section_caption("Categories", colors).into_any_element());
            for (value, count) in &categories {
                let target = me.clone();
                let selected = self.category_filter.as_deref() == Some(value.as_str());
                let label = value.clone();
                let menu_name = value.clone();
                let menu_me = me.clone();
                out.push(
                    SideItem::new(
                        SharedString::from(format!("category-{value}")),
                        value.clone(),
                    )
                    .icon("icons/folder.svg")
                    .count(*count)
                    .active(selected)
                    .on_click(move |_, _, cx| {
                        target.update(cx, |screen, cx| {
                            screen.set_category((!selected).then_some(label.clone()), cx);
                        });
                    })
                    .on_right_click(move |position, _, cx| {
                        let name = menu_name.clone();
                        menu_me.update(cx, |screen, cx| {
                            screen.open_category_menu(name, position, cx);
                        });
                    })
                    .render(cx),
                );
            }
            let new_me = me.clone();
            out.push(
                SideItem::new("category-new", "+ New category")
                    .icon("icons/add.svg")
                    .on_click(move |_, _, cx| {
                        new_me.update(cx, |screen, cx| screen.open_new_category_dialog(cx));
                    })
                    .render(cx),
            );
        }

        type Setter = fn(&mut MainScreen, Option<String>, &mut Context<MainScreen>);
        type Group<'a> = (
            &'static str,
            &'static str,
            &'static str,
            Vec<(String, usize)>,
            Option<&'a str>,
            Setter,
        );
        let groups: [Group<'_>; 2] = [
            (
                "Tags",
                "tag",
                "icons/pin.svg",
                tags,
                self.tag_filter.as_deref(),
                MainScreen::set_tag,
            ),
            (
                "Trackers",
                "tracker",
                "icons/signal.svg",
                trackers,
                self.tracker_filter.as_deref(),
                MainScreen::set_tracker,
            ),
        ];
        for (title, prefix, icon, values, current, setter) in groups {
            if values.is_empty() {
                continue;
            }
            out.push(section_caption(title, colors).into_any_element());
            for (value, count) in values {
                let target = me.clone();
                let selected = current == Some(value.as_str());
                let label = value.clone();
                out.push(
                    SideItem::new(SharedString::from(format!("{prefix}-{value}")), value)
                        .icon(icon)
                        .count(count)
                        .active(selected)
                        .on_click(move |_, _, cx| {
                            target.update(cx, |screen, cx| {
                                setter(screen, (!selected).then_some(label.clone()), cx);
                            });
                        })
                        .render(cx),
                );
            }
        }
        out
    }

    /// Render the delete confirmation overlay with the "also delete files" toggle.
    fn delete_modal(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let targets = self.targets();
        let name = match targets.as_slice() {
            [only] => format!("\u{201c}{}\u{201d}", torrent_name(only)),
            many => format!("{} torrents", many.len()),
        };
        let toggle_me = cx.entity();
        let cancel_me = cx.entity();
        let confirm_me = cx.entity();
        let card =
            modal::card(
                "Remove torrent?",
                Some(format!("{name} will be removed from the transfer list.")),
                480.0,
                cx,
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Switch::new("delete-with-files")
                            .on(self.delete_with_files)
                            .on_click(move |next, _, _, app| {
                                toggle_me.update(app, |screen, cx| {
                                    screen.delete_with_files = next;
                                    cx.notify();
                                });
                            }),
                    )
                    .child(Label::new("Also delete downloaded files from disk")),
            )
            .child(
                modal::actions()
                    .child(Button::new("delete-cancel").label("Cancel").on_click(
                        move |_, _, app| {
                            cancel_me.update(app, |screen, cx| {
                                screen.delete_prompt = false;
                                cx.notify();
                            });
                        },
                    ))
                    .child(
                        Button::new("delete-confirm")
                            .label("Remove")
                            .appearance(ButtonAppearance::Accent)
                            .on_click(move |_, _, app| {
                                confirm_me.update(app, |screen, cx| {
                                    confirm_delete_with_flag(screen, cx);
                                });
                            }),
                    ),
            );
        let keys = div()
            .id("delete-confirm-dialog")
            .track_focus(&self.delete_focus)
            .capture_key_down(cx.listener(|screen, event: &KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "escape" => {
                        screen.delete_prompt = false;
                        cx.notify();
                        cx.stop_propagation();
                    }
                    // Cancel is the default: Enter removes only through the
                    // focused Remove button, which handles the key itself.
                    "enter" if screen.delete_focus.is_focused(window) => {
                        screen.delete_prompt = false;
                        cx.notify();
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            }));
        modal::overlay(keys, card, window)
    }

    /// The bottom split: the detail pane under a top rule, at a fixed height.
    fn detail_split(&self, cx: &App) -> impl IntoElement {
        let colors = &cx.theme().colors;
        div()
            .id("detail-split")
            .flex()
            .flex_col()
            .flex_none()
            .h(px(DETAIL_HEIGHT))
            .min_h_0()
            .border_t_1()
            .border_color(colors.stroke_neutral)
            .child(self.detail.clone())
    }
}

/// How a row's state is coloured in the Progress and State columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StateTone {
    Active,
    Done,
    Paused,
    Error,
    Neutral,
}

fn state_tone(torrent: &Torrent) -> StateTone {
    let stats = torrent.stats.as_ref();
    match stats.and_then(|stats| stats.state) {
        Some(TorrentState::Error) => StateTone::Error,
        Some(TorrentState::Paused) => StateTone::Paused,
        Some(TorrentState::Live) if stats.is_some_and(|s| s.finished) => StateTone::Done,
        Some(TorrentState::Live) => StateTone::Active,
        _ => StateTone::Neutral,
    }
}

pub(crate) fn status_icon(status: StatusFilter) -> &'static str {
    match status {
        StatusFilter::All => "icons/list_tree.svg",
        StatusFilter::Live => "icons/download.svg",
        StatusFilter::Paused => "icons/pause.svg",
        StatusFilter::Error => "icons/error.svg",
        StatusFilter::Initializing => "icons/sync.svg",
    }
}

/// Progress column: a thin bar with the percentage beside it.
fn progress_cell(fraction: f32, text: &str, tone: StateTone, cx: &mut App) -> AnyElement {
    let mut bar = ProgressBar::new(fraction.clamp(0.0, 1.0)).height(6.0);
    bar = match tone {
        StateTone::Done => bar.success(),
        StateTone::Error => bar.error(),
        StateTone::Paused => bar.warning(),
        StateTone::Active | StateTone::Neutral => bar,
    };
    let colors = &cx.theme().colors;
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .w_full()
        .child(div().flex_1().min_w_0().child(bar))
        .child(
            div().w(px(44.0)).flex_none().flex().justify_end().child(
                Label::new(text.to_owned())
                    .size(LabelSize::Caption)
                    .color(muted(colors)),
            ),
        )
        .into_any_element()
}

/// State column: a colour-coded pill.
fn state_badge(text: &str, tone: StateTone, cx: &mut App) -> AnyElement {
    let colors = &cx.theme().colors;
    let (fg, bg, border) = match tone {
        StateTone::Active => (
            colors.status_info,
            colors.status_info_bg,
            colors.status_info_border,
        ),
        StateTone::Done => (
            colors.status_success,
            colors.status_success_bg,
            colors.status_success_border,
        ),
        StateTone::Paused => (
            colors.status_warning,
            colors.status_warning_bg,
            colors.status_warning_border,
        ),
        StateTone::Error => (
            colors.status_error,
            colors.status_error_bg,
            colors.status_error_border,
        ),
        StateTone::Neutral => (
            colors.on_subtle,
            colors.subtle_selected,
            colors.stroke_neutral_subtle,
        ),
    };
    div()
        .flex()
        .child(
            div()
                .px_2()
                .rounded(px(cx.theme().radii.pill))
                .bg(bg)
                .border_1()
                .border_color(border)
                .child(
                    Label::new(text.to_owned())
                        .size(LabelSize::Caption)
                        .color(fg),
                ),
        )
        .into_any_element()
}

impl gpui::EventEmitter<MainEvent> for MainScreen {}

impl Render for MainScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.autofocused {
            self.autofocused = true;
            window.focus(&self.focus, cx);
        }
        self.ensure_polling(cx);
        self.apply_to_status(cx);
        if self.delete_prompt != self.delete_focused {
            self.delete_focused = self.delete_prompt;
            let target = if self.delete_prompt {
                self.delete_return = window.focused(cx);
                self.delete_focus.clone()
            } else {
                // A context menu that opened the prompt is gone by now.
                self.delete_return
                    .take()
                    .filter(|previous| previous.is_rendered(window))
                    .unwrap_or_else(|| self.focus.clone())
            };
            window.focus(&target, cx);
        }
        if self.menu.as_ref().is_some_and(|menu| !menu.read(cx).open) {
            self.menu = None;
        }

        let me = cx.entity();
        let components = &cx.theme().components;
        let (header_height, row_height) = (
            px(components.content_tab_strip_height),
            px(COMPACT_ROW_HEIGHT),
        );
        let geometry = self.table_geometry.clone();

        let message = self
            .action_error
            .clone()
            .or_else(|| self.snapshot.error().cloned());
        let mut root = div()
            .id("main-screen")
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(|screen, event: &KeyDownEvent, window, cx| {
                if screen.delete_prompt {
                    match event.keystroke.key.as_str() {
                        "escape" => {
                            screen.delete_prompt = false;
                            cx.notify();
                            cx.stop_propagation();
                        }
                        // Focus outside the prompt: Enter must reach neither
                        // the prompt nor the table behind it.
                        "enter" if !screen.delete_focus.contains_focused(window, cx) => {
                            cx.stop_propagation();
                        }
                        _ => {}
                    }
                    return;
                }
                if event.keystroke.key == "escape" && screen.escape_closes_detail() {
                    screen.close_detail(cx);
                    window.focus(&screen.focus, cx);
                    cx.stop_propagation();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|screen, _, window, cx| {
                    if !screen.focus.contains_focused(window, cx) {
                        window.focus(&screen.focus, cx);
                    }
                }),
            )
            .on_action(cx.listener(|screen, _: &OpenAdd, _, cx| {
                screen.run(MainCommand::Add, cx);
            }))
            .on_action(cx.listener(|screen, _: &PasteMagnet, _, cx| {
                screen.open_magnet_add(true, cx);
            }))
            .on_action(cx.listener(|screen, _: &DeleteSelected, _, cx| {
                screen.run(MainCommand::Delete, cx);
            }))
            .on_action(cx.listener(|screen, _: &TogglePause, _, cx| {
                // Space presses a prompt button, not the torrent behind it.
                if screen.delete_prompt {
                    // Let the key reach the focused button.
                    cx.propagate();
                } else if screen.add.is_none() {
                    screen.toggle_pause(cx);
                }
            }))
            .on_action(cx.listener(|screen, _: &SelectAll, _, cx| {
                screen.run(MainCommand::SelectAll, cx);
            }))
            .on_action(cx.listener(|screen, _: &FocusFilter, window, cx| {
                if screen.add.is_none() {
                    let handle = screen.filter_input.focus_handle(cx);
                    window.focus(&handle, cx);
                }
            }))
            .on_action(cx.listener(|screen, _: &Refresh, _, cx| {
                screen.run(MainCommand::Refresh, cx);
            }))
            .on_action(cx.listener(|screen, _: &OpenContextMenu, _, cx| {
                if screen.add.is_none() {
                    screen.open_menu_for_selection(cx);
                }
            }))
            .on_action(cx.listener(|screen, _: &ForceStart, _, cx| {
                screen.shortcut_command(MenuCommand::Toggle(TorrentToggle::ForceStart), cx);
            }))
            .on_action(cx.listener(|screen, _: &Reannounce, _, cx| {
                screen.shortcut_command(MenuCommand::Reannounce, cx);
            }))
            .on_action(cx.listener(|screen, _: &QueueTop, _, cx| {
                screen.shortcut_command(MenuCommand::Queue(QueueMove::Top), cx);
            }))
            .on_action(cx.listener(|screen, _: &QueueUp, _, cx| {
                screen.shortcut_command(MenuCommand::Queue(QueueMove::Up), cx);
            }))
            .on_action(cx.listener(|screen, _: &QueueDown, _, cx| {
                screen.shortcut_command(MenuCommand::Queue(QueueMove::Down), cx);
            }))
            .on_action(cx.listener(|screen, _: &QueueBottom, _, cx| {
                screen.shortcut_command(MenuCommand::Queue(QueueMove::Bottom), cx);
            }))
            .on_action(cx.listener(|screen, _: &EditLimits, _, cx| {
                screen.shortcut_command(MenuCommand::Limits, cx);
            }))
            .on_action(cx.listener(|screen, _: &ToggleSequential, _, cx| {
                screen.shortcut_command(MenuCommand::Toggle(TorrentToggle::Sequential), cx);
            }))
            .on_action(cx.listener(|screen, _: &ToggleFirstLast, _, cx| {
                screen.shortcut_command(MenuCommand::Toggle(TorrentToggle::FirstLastPiece), cx);
            }))
            .on_action(cx.listener(|screen, _: &OpenFolder, _, cx| {
                screen.shortcut_command(MenuCommand::OpenFolder, cx);
            }))
            .on_action(cx.listener(|screen, _: &CopyInfoHash, _, cx| {
                screen.shortcut_command(MenuCommand::CopyInfoHash, cx);
            }))
            .on_action(cx.listener(|screen, _: &ExportTorrent, _, cx| {
                screen.shortcut_command(MenuCommand::ExportTorrent, cx);
            }))
            .flex()
            .flex_col()
            .flex_1()
            .size_full()
            .min_h_0()
            .min_w_0();
        if let Some(message) = message {
            root = root.child(
                div()
                    .px_3()
                    .pt_2()
                    .child(MessageBar::new(message).intent(MessageIntent::Error)),
            );
        }
        let table_area = div()
            .id("torrent-table-area")
            .tab_index(0)
            .relative()
            .key_context("TorrentTable")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .capture_key_down(cx.listener(|screen, event: &KeyDownEvent, _, cx| {
                if screen.handle_table_key(event, cx) {
                    cx.stop_propagation();
                }
            }))
            .child(
                // The canvas shares the table's box exactly (no padding between them),
                // so the keyboard-opened menu lands on the selected row.
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(
                        canvas(
                            move |bounds, _, _| {
                                geometry.set(TableGeometry {
                                    bounds,
                                    header_height,
                                    row_height,
                                });
                            },
                            |_, (), _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    )
                    .child(self.table(&me)),
            );
        #[cfg(test)]
        let table_area = table_area.debug_selector(|| "torrent-table-area".into());
        root = root.child(table_area);
        if self.detail_open {
            root = root.child(self.detail_split(cx));
        }
        if let Some(menu) = &self.menu {
            root = root.child(menu.clone());
        }
        if let Some(add) = &self.add {
            root = root.child(add.clone());
        }
        if let Some(dialog) = &self.bulk_edit {
            root = root.child(dialog.clone());
        }
        if let Some(dialog) = &self.category_dialog {
            root = root.child(dialog.clone());
        }
        if let Some(dialog) = &self.torrent_edit {
            root = root.child(dialog.clone());
        }
        if let Some(dialog) = &self.limits_dialog {
            root = root.child(dialog.clone());
        }
        if self.delete_prompt {
            root = root.child(self.delete_modal(window, cx));
        }
        root = root.child(self.toasts.clone());
        root
    }
}

#[derive(Clone, Copy)]
enum SelectionMovement {
    Previous,
    Next,
    First,
    Last,
}

/// Where the table was painted and how tall its header and rows are, so a menu opened from
/// the keyboard (Shift+F10) appears beside the selected row.
#[derive(Clone, Copy, Default)]
struct TableGeometry {
    bounds: Bounds<Pixels>,
    header_height: Pixels,
    row_height: Pixels,
}

impl TableGeometry {
    /// One pixel each for the header rule and every row rule. The table is
    /// borderless, so there is no outer border above the header.
    const RULE: Pixels = px(1.0);

    fn first_row_top(&self) -> Pixels {
        self.bounds.origin.y + self.header_height + Self::RULE
    }

    fn row_stride(&self) -> Pixels {
        self.row_height + Self::RULE
    }

    /// Where a menu opened from the keyboard for row `index` goes.
    fn row_origin(&self, index: usize) -> Point<Pixels> {
        Point {
            x: self.bounds.origin.x + px(24.0),
            y: self.first_row_top() + self.row_stride() * index as f32 + self.row_height,
        }
    }
}

/// A command from the row context menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MenuCommand {
    Start,
    Stop,
    Recheck,
    Toggle(TorrentToggle),
    Reannounce,
    Queue(QueueMove),
    Limits,
    OpenFolder,
    ExportTorrent,
    CopyInfoHash,
    SetCategory(Option<String>),
    BulkEdit,
    CategoryLimits,
    SetLocation,
    Rename,
    CopyMagnet,
    CopyName,
    Delete,
}

/// One daemon call for one torrent.
#[derive(Clone, Debug, PartialEq)]
enum Job {
    Row(RowAction),
    Forget,
    Recheck,
    Category(Option<String>),
    Toggle(TorrentToggle, bool),
    Reannounce,
    Queue(QueueMove),
    Limits(TorrentLimits),
}

/// Which context-menu items apply to the current targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MenuAvailability {
    /// At least one target has a daemon id.
    any: bool,
    start: bool,
    stop: bool,
    recheck: bool,
    category: bool,
    edit: bool,
    copy: bool,
    delete: bool,
}

impl MenuAvailability {
    fn of(targets: &[&Torrent]) -> Self {
        let state = |torrent: &&Torrent| torrent.stats.as_ref().and_then(|stats| stats.state);
        let has_id = |torrent: &&Torrent| torrent.id.is_some();
        let any = |test: &dyn Fn(&&Torrent) -> bool| targets.iter().any(test);
        Self {
            any: any(&has_id),
            start: any(&|t| has_id(t) && !is_running(state(t))),
            stop: any(&|t| has_id(t) && is_stoppable(state(t))),
            recheck: any(&|t| has_id(t) && state(t) != Some(TorrentState::Initializing)),
            category: any(&has_id),
            edit: targets.len() == 1 && any(&has_id),
            copy: !targets.is_empty(),
            delete: any(&has_id),
        }
    }
}

/// Live or still starting: there is nothing for Start to do.
fn is_running(state: Option<TorrentState>) -> bool {
    matches!(state, Some(TorrentState::Live | TorrentState::Initializing))
}

/// Running, starting or of unknown state: Stop has something to do.
fn is_stoppable(state: Option<TorrentState>) -> bool {
    matches!(
        state,
        None | Some(TorrentState::Live | TorrentState::Initializing)
    )
}

/// The daemon calls a menu command makes, one per target it applies to.
fn menu_jobs(targets: &[&Torrent], command: &MenuCommand) -> Vec<(u64, Job)> {
    let enable = match command {
        MenuCommand::Toggle(toggle) => !toggle_checked(targets, *toggle),
        _ => false,
    };
    let mut jobs: Vec<(u64, Job)> = targets
        .iter()
        .filter_map(|torrent| {
            let id = torrent.id?;
            let state = torrent.stats.as_ref().and_then(|stats| stats.state);
            let job = match command {
                MenuCommand::Start if !is_running(state) => Job::Row(RowAction::Start),
                MenuCommand::Stop if is_stoppable(state) => Job::Row(RowAction::Pause),
                MenuCommand::Recheck if state != Some(TorrentState::Initializing) => Job::Recheck,
                MenuCommand::SetCategory(category) => Job::Category(category.clone()),
                MenuCommand::Toggle(toggle) => Job::Toggle(*toggle, enable),
                MenuCommand::Reannounce => Job::Reannounce,
                MenuCommand::Queue(movement) => Job::Queue(*movement),
                _ => return None,
            };
            Some((id, job))
        })
        .collect();
    if let MenuCommand::Queue(movement) = command {
        order_queue_moves(targets, *movement, &mut jobs);
    }
    jobs
}

/// Order queue moves so a multi-selection keeps its relative order. Up and Bottom run
/// front to back; Down and Top run back to front, so the first target ends up first.
fn order_queue_moves(targets: &[&Torrent], movement: QueueMove, jobs: &mut [(u64, Job)]) {
    let position = |id: u64| {
        targets
            .iter()
            .find(|t| t.id == Some(id))
            .and_then(|t| t.flags)
            .map_or(i64::MAX, |flags| flags.queue_position)
    };
    jobs.sort_by_key(|(id, _)| position(*id));
    if matches!(movement, QueueMove::Top | QueueMove::Down) {
        jobs.reverse();
    }
}

/// A toggle shows as checked when every target that reports flags has it on.
fn toggle_checked(targets: &[&Torrent], toggle: TorrentToggle) -> bool {
    let mut flagged = targets.iter().filter_map(|t| t.flags.as_ref()).peekable();
    flagged.peek().is_some() && flagged.all(|flags| toggle.is_on(flags))
}

/// Distinct download folders of the targets, in target order.
fn distinct_folders(targets: &[&Torrent]) -> Vec<String> {
    let mut folders: Vec<String> = Vec::new();
    for torrent in targets {
        let folder = &torrent.output_folder;
        if !folder.is_empty() && !folders.contains(folder) {
            folders.push(folder.clone());
        }
    }
    folders
}

/// `<name>.torrent`, with characters file systems reject replaced by `_`.
fn export_file_name(torrent: &Torrent) -> String {
    let name: String = torrent_name(torrent)
        .chars()
        .map(|c| {
            if c.is_control() || "/\\:*?\"<>|".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let name = name.trim().trim_matches('.');
    let name = if name.is_empty() {
        torrent.info_hash.as_str()
    } else {
        name
    };
    format!("{name}.torrent")
}

/// The context-menu command behind a command-palette entry id.
pub(crate) fn palette_command(id: &str) -> Option<MenuCommand> {
    Some(match id {
        "force-start" => MenuCommand::Toggle(TorrentToggle::ForceStart),
        "reannounce" => MenuCommand::Reannounce,
        "queue-top" => MenuCommand::Queue(QueueMove::Top),
        "queue-up" => MenuCommand::Queue(QueueMove::Up),
        "queue-down" => MenuCommand::Queue(QueueMove::Down),
        "queue-bottom" => MenuCommand::Queue(QueueMove::Bottom),
        "limits" => MenuCommand::Limits,
        "sequential" => MenuCommand::Toggle(TorrentToggle::Sequential),
        "first-last" => MenuCommand::Toggle(TorrentToggle::FirstLastPiece),
        "super-seeding" => MenuCommand::Toggle(TorrentToggle::SuperSeeding),
        "open-folder" => MenuCommand::OpenFolder,
        "export-torrent" => MenuCommand::ExportTorrent,
        "copy-hash" => MenuCommand::CopyInfoHash,
        "set-location" => MenuCommand::SetLocation,
        _ => return None,
    })
}

/// Clipboard text for Copy magnet link and Copy name: one line per target.
fn copy_text(targets: &[&Torrent], command: &MenuCommand) -> Option<String> {
    if targets.is_empty() {
        return None;
    }
    let lines: Vec<String> = targets
        .iter()
        .map(|torrent| match command {
            MenuCommand::CopyMagnet => magnet_link(torrent),
            MenuCommand::CopyInfoHash => torrent.info_hash.clone(),
            _ => torrent_name(torrent),
        })
        .collect();
    Some(lines.join("\n"))
}

/// `magnet:?xt=urn:btih:<hash>&dn=<name>`, with the name percent-encoded.
fn magnet_link(torrent: &Torrent) -> String {
    let mut link = format!("magnet:?xt=urn:btih:{}", torrent.info_hash);
    if let Some(name) = torrent.name.as_deref().filter(|name| !name.is_empty()) {
        link.push_str("&dn=");
        for byte in name.bytes() {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                link.push(char::from(byte));
            } else {
                link.push_str(&format!("%{byte:02X}"));
            }
        }
    }
    link
}

/// Sorted, distinct, non-empty category names in use.
fn category_names(torrents: Option<&[Torrent]>) -> Vec<String> {
    let mut names: Vec<String> = torrents
        .unwrap_or_default()
        .iter()
        .filter_map(|torrent| torrent.category.clone())
        .filter(|name| !name.is_empty())
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Hand a context-menu command to the screen entity.
fn run_menu_command(me: &Entity<MainScreen>, app: &mut App, command: MenuCommand) {
    me.update(app, |screen, cx| screen.run_menu_command(command, cx));
}

/// Shown in the table when the daemon has no torrents.
pub const NO_TORRENTS: &str = "No torrents yet.";

/// Run a confirmed delete, respecting the "also delete files" toggle.
fn confirm_delete_with_flag(screen: &mut MainScreen, cx: &mut Context<MainScreen>) {
    let with_files = screen.delete_with_files;
    screen.delete_prompt = false;
    let job = if with_files {
        Job::Row(RowAction::Delete)
    } else {
        Job::Forget
    };
    let jobs: Vec<(u64, Job)> = screen
        .targets()
        .into_iter()
        .filter_map(|torrent| torrent.id.map(|id| (id, job.clone())))
        .collect();
    screen.run_jobs(jobs, cx);
}

fn snapshot_of(screen: &mut MainScreen) -> &mut AsyncResource<Snapshot, String> {
    &mut screen.snapshot
}

/// Whether a torrent passes the sidebar status filter.
fn matches_filter(filter: StatusFilter, torrent: &Torrent) -> bool {
    let state = torrent.stats.as_ref().and_then(|stats| stats.state);
    match filter {
        StatusFilter::All => true,
        StatusFilter::Live => state == Some(TorrentState::Live),
        StatusFilter::Paused => state == Some(TorrentState::Paused),
        StatusFilter::Error => state == Some(TorrentState::Error),
        StatusFilter::Initializing => state == Some(TorrentState::Initializing),
    }
}

fn parse_status(value: &str) -> Option<StatusFilter> {
    StatusFilter::ALL
        .into_iter()
        .find(|status| status.label() == value)
}

fn tracker_host(url: &str) -> Option<String> {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let host = rest.split(['/', ':']).next().unwrap_or("");
    (!host.is_empty()).then(|| host.to_owned())
}

fn row_id(torrent: &Torrent) -> String {
    torrent
        .id
        .map_or_else(|| torrent.info_hash.clone(), |id| id.to_string())
}

fn torrent_name(torrent: &Torrent) -> String {
    torrent
        .name
        .clone()
        .unwrap_or_else(|| torrent.info_hash.clone())
}

fn total_bytes(torrent: &Torrent) -> u64 {
    torrent
        .stats
        .as_ref()
        .map_or_default(|stats| stats.total_bytes)
}

fn done_fraction(torrent: &Torrent) -> f64 {
    match torrent.stats.as_ref() {
        Some(stats) if stats.total_bytes > 0 => {
            stats.progress_bytes as f64 / stats.total_bytes as f64
        }
        _ => 0.0,
    }
}

/// Live download speed in bytes per second (the daemon reports MiB/s).
fn download_bytes_per_sec(torrent: &Torrent) -> f64 {
    torrent
        .stats
        .as_ref()
        .and_then(|stats| stats.live.as_ref())
        .map_or_default(|live| live.download_speed.mbps * 1024.0 * 1024.0)
}

fn upload_speed(torrent: &Torrent) -> rtbit_client::Speed {
    torrent
        .stats
        .as_ref()
        .and_then(|stats| stats.live.as_ref())
        .map(|live| live.upload_speed.clone())
        .unwrap_or_default()
}

fn upload_text(torrent: &Torrent) -> String {
    format::speed(&upload_speed(torrent))
}

fn size_text(torrent: &Torrent) -> String {
    format::bytes(total_bytes(torrent))
}

fn progress_text(torrent: &Torrent) -> String {
    format!("{:.1}%", done_fraction(torrent) * 100.0)
}

fn speed_text(torrent: &Torrent) -> String {
    let speed = torrent
        .stats
        .as_ref()
        .and_then(|stats| stats.live.as_ref())
        .map(|live| live.download_speed.clone())
        .unwrap_or_default();
    format::speed(&speed)
}

/// The State badge's Title-cased label: `Seeding` for a finished live torrent,
/// `Downloading` for an unfinished one, `Paused`, `Error`. Missing files and the
/// initial check keep their specific labels (`Files missing`, `Checking 40%`,
/// `Queued for check`).
fn state_of(torrent: &Torrent) -> String {
    let stats = torrent.stats.as_ref();
    let initializing = stats.and_then(|stats| stats.state) == Some(TorrentState::Initializing);
    if initializing || format::is_missing_files(stats) {
        return format::row_state_label(stats);
    }
    match state_tone(torrent) {
        StateTone::Done => "Seeding".to_owned(),
        StateTone::Active => "Downloading".to_owned(),
        StateTone::Paused => "Paused".to_owned(),
        StateTone::Error => "Error".to_owned(),
        StateTone::Neutral => match stats.and_then(|stats| stats.state) {
            Some(TorrentState::Other) => "Other".to_owned(),
            _ => "—".to_owned(),
        },
    }
}

/// Seconds left at the current download speed, or `None` when nothing is moving.
fn eta_seconds(torrent: &Torrent) -> Option<f64> {
    let stats = torrent.stats.as_ref()?;
    let remaining = stats.total_bytes.saturating_sub(stats.progress_bytes) as f64;
    let rate = download_bytes_per_sec(torrent);
    if remaining > 0.0 && rate > 0.0 {
        Some(remaining / rate)
    } else {
        None
    }
}

fn eta_text(torrent: &Torrent) -> String {
    match eta_seconds(torrent) {
        None => "—".to_owned(),
        Some(secs) => {
            let total = secs.round() as u64;
            let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
            if h > 0 {
                format!("{h}h {m:02}m")
            } else if m > 0 {
                format!("{m}m {s:02}s")
            } else {
                format!("{s}s")
            }
        }
    }
}

/// Row height of the compact table (`DataTable::compact`).
const COMPACT_ROW_HEIGHT: f32 = 26.0;

/// One torrent-table column: its id (also the sort and prefs key), header,
/// default width and alignment, and whether the user may hide it.
#[derive(Debug)]
pub(crate) struct ColumnSpec {
    pub id: &'static str,
    pub title: &'static str,
    width: f32,
    align: DataCellAlign,
    /// Listed in the header menu; required columns are always shown.
    pub optional: bool,
    /// Shown until the user hides it.
    pub default_visible: bool,
}

const fn column(
    id: &'static str,
    title: &'static str,
    width: f32,
    align: DataCellAlign,
    optional: bool,
    default_visible: bool,
) -> ColumnSpec {
    ColumnSpec {
        id,
        title,
        width,
        align,
        optional,
        default_visible,
    }
}

/// Every column in display order. The default set fits a 1280px window.
pub(crate) const COLUMNS: &[ColumnSpec] = &[
    column("name", "Name", 320.0, DataCellAlign::Start, false, true),
    column("size", "Size", 84.0, DataCellAlign::End, false, true),
    column(
        "progress",
        "Progress",
        140.0,
        DataCellAlign::Start,
        false,
        true,
    ),
    column("speed", "Down", 92.0, DataCellAlign::End, false, true),
    column("upload", "Up", 92.0, DataCellAlign::End, false, true),
    column("eta", "ETA", 76.0, DataCellAlign::End, false, true),
    column("ratio", "Ratio", 64.0, DataCellAlign::End, true, true),
    column("seeds", "Seeds", 64.0, DataCellAlign::End, true, false),
    column("peers", "Peers", 64.0, DataCellAlign::End, true, false),
    column("state", "State", 120.0, DataCellAlign::Start, false, true),
    column(
        "category",
        "Category",
        110.0,
        DataCellAlign::Start,
        true,
        false,
    ),
    column(
        "added_on",
        "Added On",
        130.0,
        DataCellAlign::End,
        true,
        false,
    ),
];

/// The cell for column `spec` on `torrent`.
fn cell(spec: &ColumnSpec, torrent: &Torrent) -> DataCell {
    let tone = state_tone(torrent);
    match spec.id {
        "name" => {
            let name = torrent_name(torrent);
            let label = name.clone();
            let glyph = status_glyph(torrent);
            DataCell::new(name).element(move |_, cx| name_cell(glyph, &label, tone, cx))
        }
        "progress" => {
            let fraction = done_fraction(torrent) as f32;
            let progress = progress_text(torrent);
            let label = progress.clone();
            DataCell::new(progress).element(move |_, cx| progress_cell(fraction, &label, tone, cx))
        }
        "state" => {
            let state = state_of(torrent);
            let label = state.clone();
            DataCell::new(state).element(move |_, cx| state_badge(&label, tone, cx))
        }
        id => DataCell::new(plain_text(id, torrent)).align(spec.align),
    }
}

/// Display text for the columns drawn as plain text.
fn plain_text(column: &str, torrent: &Torrent) -> String {
    match column {
        "size" => size_text(torrent),
        "speed" => speed_text(torrent),
        "upload" => upload_text(torrent),
        "eta" => eta_text(torrent),
        "ratio" => ratio(torrent).map_or_else(|| "—".to_owned(), |r| format!("{r:.2}")),
        "seeds" => seeds(torrent).map_or_else(|| "—".to_owned(), |n| n.to_string()),
        "peers" => peers(torrent).map_or_else(|| "—".to_owned(), |n| n.to_string()),
        "category" => torrent.category.clone().unwrap_or_default(),
        "added_on" => torrent
            .added_on
            .map_or_else(|| "—".to_owned(), added_on_text),
        _ => String::new(),
    }
}

/// Uploaded over downloaded bytes, or `None` before anything has arrived.
fn ratio(torrent: &Torrent) -> Option<f64> {
    let stats = torrent.stats.as_ref()?;
    if stats.progress_bytes == 0 {
        return None;
    }
    Some(stats.uploaded_bytes as f64 / stats.progress_bytes as f64)
}

fn live_snapshot(torrent: &Torrent) -> Option<&rtbit_client::LiveSnapshot> {
    torrent.stats.as_ref()?.live.as_ref()?.snapshot.as_ref()
}

fn seeds(torrent: &Torrent) -> Option<u32> {
    live_snapshot(torrent).map(|snap| snap.connected_seeders)
}

fn peers(torrent: &Torrent) -> Option<u32> {
    live_snapshot(torrent).map(|snap| snap.connected_leechers)
}

/// `YYYY-MM-DD HH:MM` (UTC) for a Unix timestamp.
fn added_on_text(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Civil date from days since 1970-01-01 (H. Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        rem / 3600,
        (rem % 3600) / 60
    )
}

/// Leading status icon for a row, one per state the State column names.
fn status_glyph(torrent: &Torrent) -> &'static str {
    let stats = torrent.stats.as_ref();
    if format::is_missing_files(stats) {
        return "icons/warning.svg";
    }
    if stats.and_then(|stats| stats.state) == Some(TorrentState::Initializing) {
        return "icons/arrow_sync.svg";
    }
    match state_tone(torrent) {
        StateTone::Active => "icons/download.svg",
        StateTone::Done => "icons/upload.svg",
        StateTone::Paused => "icons/pause.svg",
        StateTone::Error => "icons/error_circle.svg",
        StateTone::Neutral => "icons/info.svg",
    }
}

/// Name column: the status icon, tinted by state, then the name.
fn name_cell(glyph: &'static str, name: &str, tone: StateTone, cx: &mut App) -> AnyElement {
    let colors = &cx.theme().colors;
    let tint = match tone {
        StateTone::Active => colors.status_info,
        StateTone::Done => colors.status_success,
        StateTone::Paused => colors.status_warning,
        StateTone::Error => colors.status_error,
        StateTone::Neutral => muted(colors),
    };
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .w_full()
        .min_w_0()
        .child(Icon::new(glyph).size(IconSize::Sm).color(tint))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(name.to_owned()),
        )
        .into_any_element()
}

/// Ordering for one sortable column. Unknown columns keep daemon order.
fn column_order(column: &str, a: &Torrent, b: &Torrent) -> Ordering {
    match column {
        "name" => torrent_name(a).cmp(&torrent_name(b)),
        "size" => total_bytes(a).cmp(&total_bytes(b)),
        "progress" => done_fraction(a).total_cmp(&done_fraction(b)),
        "speed" => download_bytes_per_sec(a).total_cmp(&download_bytes_per_sec(b)),
        "upload" => upload_speed(a).mbps.total_cmp(&upload_speed(b).mbps),
        "eta" => eta_seconds(a)
            .unwrap_or(f64::INFINITY)
            .total_cmp(&eta_seconds(b).unwrap_or(f64::INFINITY)),
        "state" => state_of(a).cmp(&state_of(b)),
        "ratio" => ratio(a)
            .unwrap_or(-1.0)
            .total_cmp(&ratio(b).unwrap_or(-1.0)),
        "seeds" => seeds(a).cmp(&seeds(b)),
        "peers" => peers(a).cmp(&peers(b)),
        "category" => a
            .category
            .as_deref()
            .unwrap_or("")
            .to_lowercase()
            .cmp(&b.category.as_deref().unwrap_or("").to_lowercase()),
        "added_on" => a.added_on.cmp(&b.added_on),
        _ => Ordering::Equal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use std::time::Duration;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const FIXTURES: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rtbit-client/tests/fixtures"
    );

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(format!("{FIXTURES}/{name}")).unwrap()
    }

    /// Serve the login, torrent list and stats fixtures, plus a pause endpoint.
    /// Returns the bridge (already logged in) and the runtime and server to inspect.
    fn daemon(cx: &mut TestAppContext) -> (tokio::runtime::Runtime, MockServer) {
        // Replies wake gpui tasks from tokio threads, which is real (not simulated) concurrency.
        cx.executor().allow_parking();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let server = runtime.block_on(async {
            let server = MockServer::start().await;
            for (route, file) in [
                ("/auth/login", "login.json"),
                ("/torrents", "torrents.json"),
                ("/stats", "stats.json"),
            ] {
                let method_name = if route == "/auth/login" {
                    "POST"
                } else {
                    "GET"
                };
                Mock::given(method(method_name))
                    .and(path(route))
                    .respond_with(
                        ResponseTemplate::new(200).set_body_raw(fixture(file), "application/json"),
                    )
                    .mount(&server)
                    .await;
            }
            Mock::given(method("POST"))
                .and(path("/torrents/3/pause"))
                .respond_with(ResponseTemplate::new(200))
                .mount(&server)
                .await;
            server
        });
        let bridge = Bridge::new(&server.uri()).unwrap();
        // Log in on the bridge's own runtime; the test thread only waits for the reply.
        let login =
            bridge.call(|client| async move { client.lock().await.login("admin", "secret").await });
        let reply = bridge.runtime().block_on(login).unwrap();
        reply.unwrap();
        cx.update(|cx| bridge.install(cx));
        (runtime, server)
    }

    /// Step gpui until `done` holds. Replies arrive from tokio threads.
    fn drive(cx: &mut TestAppContext, mut done: impl FnMut(&mut TestAppContext) -> bool) {
        for _ in 0..500 {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("daemon reply never arrived");
    }

    /// A row with the given size, built from public fields (no JSON parser needed).
    fn row(name: &str, total_bytes: u64) -> Torrent {
        Torrent {
            id: Some(1),
            info_hash: name.to_owned(),
            name: Some(name.to_owned()),
            output_folder: String::new(),
            total_pieces: 0,
            category: None,
            tags: None,
            trackers: None,
            files: None,
            flags: None,
            added_on: None,
            stats: Some(rtbit_client::TorrentStats {
                total_bytes,
                ..Default::default()
            }),
        }
    }

    #[test]
    fn default_columns_fit_and_optional_ones_are_listed() {
        let optional: Vec<_> = COLUMNS
            .iter()
            .filter(|spec| spec.optional)
            .map(|spec| spec.id)
            .collect();
        assert_eq!(
            optional,
            ["ratio", "seeds", "peers", "category", "added_on"]
        );
        let width: f32 = COLUMNS
            .iter()
            .filter(|spec| spec.default_visible)
            .map(|spec| spec.width)
            .sum();
        // Leaves room for the sidebar in a 1280px window.
        assert!(width <= 1040.0, "{width}");
        // Every column has a real sort key, not the daemon-order fallback.
        let (mut a, mut b) = (row("a", 1), row("b", 2));
        a.category = Some("a".into());
        b.category = Some("b".into());
        a.added_on = Some(1);
        b.added_on = Some(2);
        a.stats.as_mut().unwrap().progress_bytes = 10;
        b.stats.as_mut().unwrap().progress_bytes = 10;
        b.stats.as_mut().unwrap().uploaded_bytes = 20;
        let snap = |n| rtbit_client::LiveSpeeds {
            snapshot: Some(rtbit_client::LiveSnapshot {
                connected_seeders: n,
                connected_leechers: n,
            }),
            ..Default::default()
        };
        a.stats.as_mut().unwrap().live = Some(snap(1));
        b.stats.as_mut().unwrap().live = Some(snap(2));
        for spec in COLUMNS
            .iter()
            .filter(|spec| !matches!(spec.id, "state" | "eta" | "speed" | "upload" | "progress"))
        {
            assert_eq!(column_order(spec.id, &a, &b), Ordering::Less, "{}", spec.id);
        }
    }

    #[test]
    fn new_columns_format_ratio_peers_and_dates() {
        let mut t = row("a", 100);
        assert_eq!(plain_text("ratio", &t), "—");
        assert_eq!(plain_text("seeds", &t), "—");
        assert_eq!(plain_text("added_on", &t), "—");
        t.stats.as_mut().unwrap().progress_bytes = 100;
        t.stats.as_mut().unwrap().uploaded_bytes = 150;
        assert_eq!(plain_text("ratio", &t), "1.50");
        t.added_on = Some(1_700_000_000);
        assert_eq!(plain_text("added_on", &t), "2023-11-14 22:13");
        assert_eq!(added_on_text(0), "1970-01-01 00:00");
        assert_eq!(added_on_text(951_782_400), "2000-02-29 00:00");
    }

    #[test]
    fn status_glyphs_follow_the_state_and_are_bundled() {
        use gpui::AssetSource as _;
        let assets = fluent_app::FluentAssets::new(None);
        let generic = assets.load("icons/not-a-real-icon.svg").unwrap().unwrap();
        let mut glyphs = Vec::new();
        for state in [
            TorrentState::Live,
            TorrentState::Paused,
            TorrentState::Error,
            TorrentState::Initializing,
            TorrentState::Other,
        ] {
            glyphs.push(status_glyph(&with_state(1, state)));
        }
        let mut seeding = with_state(1, TorrentState::Live);
        seeding.stats.as_mut().unwrap().finished = true;
        glyphs.push(status_glyph(&seeding));
        let mut missing = with_state(1, TorrentState::Paused);
        missing.stats.as_mut().unwrap().error =
            Some("payload is missing or incomplete on read-only storage: x".into());
        glyphs.push(status_glyph(&missing));
        let distinct: HashSet<_> = glyphs.iter().collect();
        assert_eq!(distinct.len(), glyphs.len(), "{glyphs:?}");
        for glyph in glyphs {
            assert_ne!(assets.load(glyph).unwrap().unwrap(), generic, "{glyph}");
        }
    }

    #[gpui::test]
    fn column_visibility_toggles_and_persists_in_prefs(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, _rt, _server) = shortcut_screen(cx);
        screen.update(vcx, |s, cx| {
            assert!(s.column_visible("name"));
            assert!(s.column_visible("ratio"));
            assert!(!s.column_visible("seeds"));
            s.set_column_visible("seeds", true, cx);
            s.set_column_visible("ratio", false, cx);
            // Required columns cannot be hidden.
            s.set_column_visible("name", false, cx);
            assert!(s.column_visible("seeds"));
            assert!(!s.column_visible("ratio"));
            assert!(s.column_visible("name"));
            assert_eq!(s.prefs.columns.get("seeds"), Some(&true));
            assert_eq!(s.prefs.columns.get("ratio"), Some(&false));
            let ids: Vec<_> = s.visible_columns().iter().map(|c| c.id).collect();
            assert!(ids.contains(&"seeds") && !ids.contains(&"ratio"));
            // Back to the default removes the override.
            s.set_column_visible("seeds", false, cx);
            assert!(!s.prefs.columns.contains_key("seeds"));
        });
    }

    #[test]
    fn size_sorts_numerically_not_by_text() {
        let small = row("small", 9);
        let big = row("big", 10);
        // Text order would put "10" before "9"; the column must sort by value.
        assert_eq!(column_order("size", &small, &big), Ordering::Less);
    }

    #[test]
    fn numeric_columns_sort_by_value() {
        let (mut slow, mut fast) = (row("a", 1), row("b", 1));
        let live = |mbps| rtbit_client::LiveSpeeds {
            download_speed: rtbit_client::Speed {
                mbps,
                human_readable: String::new(),
            },
            upload_speed: rtbit_client::Speed {
                mbps,
                human_readable: String::new(),
            },
            ..Default::default()
        };
        slow.stats.as_mut().unwrap().live = Some(live(9.0));
        fast.stats.as_mut().unwrap().live = Some(live(10.0));
        for column in ["speed", "upload"] {
            assert_eq!(
                column_order(column, &slow, &fast),
                Ordering::Less,
                "{column}"
            );
        }
        let (mut half, mut most) = (row("a", 100), row("b", 100));
        half.stats.as_mut().unwrap().progress_bytes = 9;
        most.stats.as_mut().unwrap().progress_bytes = 10;
        assert_eq!(column_order("progress", &half, &most), Ordering::Less);
    }

    #[test]
    fn eta_is_dash_without_speed() {
        assert_eq!(eta_text(&row("idle", 100)), "—");
    }

    #[gpui::test]
    fn poll_fills_rows_and_feeds_status_bar(cx: &mut TestAppContext) {
        let (_runtime, _server) = daemon(cx);
        let status = cx.new(|_| StatusBar::new());
        let screen = cx.new(|cx| MainScreen::new(status.clone(), cx));
        screen.update(cx, |screen, cx| {
            screen._poller = Some(Bridge::poll_snapshot(
                cx,
                snapshot_of,
                MainScreen::on_poll_health_cb,
            ));
        });
        drive(cx, |cx| screen.read_with(cx, |s, _| s.torrent_count() > 0));
        screen.read_with(cx, |screen, _| {
            let rows = screen.visible_rows();
            assert_eq!(rows[0].name.as_deref(), Some("example"));
        });
    }

    #[gpui::test]
    fn confirmed_delete_with_files_hits_daemon_once(cx: &mut TestAppContext) {
        let (runtime, server) = daemon(cx);
        runtime.block_on(
            Mock::given(method("POST"))
                .and(path("/torrents/3/delete"))
                .respond_with(ResponseTemplate::new(200))
                .mount(&server),
        );
        let status = cx.new(|_| StatusBar::new());
        let screen = cx.new(|cx| MainScreen::new(status.clone(), cx));
        screen.update(cx, |screen, cx| {
            screen._load = Some(Bridge::load(screen, cx, snapshot_of, fetch_snapshot));
        });
        drive(cx, |cx| screen.read_with(cx, |s, _| s.torrent_count() > 0));
        screen.update(cx, |screen, cx| {
            screen.select_row("3", cx);
            screen.delete_with_files = true;
            confirm_delete_with_flag(screen, cx);
        });
        drive(cx, |cx| screen.read_with(cx, |s, _| s.selected.is_none()));
        screen.read_with(cx, |s, _| assert!(s.action_error.is_none()));
        assert_eq!(posts_to(&runtime, &server, "/torrents/3/delete"), 1);
    }

    #[gpui::test]
    fn selecting_a_row_loads_its_detail(cx: &mut TestAppContext) {
        let (runtime, server) = daemon(cx);
        let bitfield = ResponseTemplate::new(200)
            .set_body_bytes(vec![0b1000_0000u8])
            .insert_header("x-bitfield-len", "10");
        let json =
            |name: &str| ResponseTemplate::new(200).set_body_raw(fixture(name), "application/json");
        for (route, response) in [
            ("/torrents/3", json("torrent.json")),
            ("/torrents/3/trackers", json("trackers.json")),
            ("/torrents/3/peer_stats", json("peers.json")),
            ("/torrents/3/haves", bitfield),
        ] {
            runtime.block_on(
                Mock::given(method("GET"))
                    .and(path(route))
                    .respond_with(response)
                    .mount(&server),
            );
        }
        let status = cx.new(|_| StatusBar::new());
        let screen = cx.new(|cx| MainScreen::new(status.clone(), cx));
        screen.update(cx, |screen, cx| {
            screen._load = Some(Bridge::load(screen, cx, snapshot_of, fetch_snapshot));
        });
        drive(cx, |cx| screen.read_with(cx, |s, _| s.torrent_count() > 0));
        screen.update(cx, |screen, cx| screen.select_row("3", cx));
        let detail = screen.read_with(cx, |s, _| s.detail.clone());
        drive(cx, |cx| detail.read_with(cx, |p, _| p.snapshot().is_some()));
        detail.read_with(cx, |pane, _| {
            assert_eq!(pane.torrent_id(), Some(3));
            assert!(pane.error().is_none());
        });
    }

    #[gpui::test]
    fn keyboard_navigation_moves_extends_and_jumps_selection(cx: &mut TestAppContext) {
        let (_runtime, _server) = daemon(cx);
        let status = cx.new(|_| StatusBar::new());
        let screen = cx.new(|cx| MainScreen::new(status, cx));
        screen.update(cx, |screen, cx| {
            screen._load = Some(Bridge::load(screen, cx, snapshot_of, fetch_snapshot));
        });
        drive(cx, |cx| screen.read_with(cx, |s, _| s.torrent_count() > 0));
        screen.update(cx, |screen, cx| {
            let mut snapshot = screen.snapshot.ready_value().unwrap().clone();
            for id in [4, 5] {
                let mut torrent = snapshot.torrents.torrents[0].clone();
                torrent.id = Some(id);
                torrent.name = Some(format!("torrent-{id}"));
                snapshot.torrents.torrents.push(torrent);
            }
            snapshot.torrents.total = 3;
            screen.snapshot = AsyncResource::ready(snapshot);

            screen.move_selection(SelectionMovement::Next, false, cx);
            assert_eq!(screen.selected.as_deref(), Some("4"));
            screen.move_selection(SelectionMovement::Next, true, cx);
            assert_eq!(screen.selected.as_deref(), Some("5"));
            assert_eq!(screen.marked.len(), 2);
            assert!(screen.marked.contains("4"));
            assert!(screen.marked.contains("5"));
            screen.move_selection(SelectionMovement::First, false, cx);
            assert_eq!(screen.selected.as_deref(), Some("3"));
            screen.move_selection(SelectionMovement::Last, false, cx);
            assert_eq!(screen.selected.as_deref(), Some("5"));
        });
    }

    #[gpui::test]
    fn enter_opens_and_escape_closes_detail(cx: &mut TestAppContext) {
        let (_runtime, _server) = daemon(cx);
        let status = cx.new(|_| StatusBar::new());
        let screen = cx.new(|cx| MainScreen::new(status, cx));
        screen.update(cx, |screen, cx| {
            screen._load = Some(Bridge::load(screen, cx, snapshot_of, fetch_snapshot));
        });
        drive(cx, |cx| screen.read_with(cx, |s, _| s.torrent_count() > 0));
        screen.update(cx, |screen, cx| {
            screen.selected = Some("3".to_owned());
            screen.open_detail(cx);
            assert!(screen.detail_open, "Enter must open the detail pane");
            screen.close_detail(cx);
            assert!(!screen.detail_open, "Escape must close the detail pane");
        });
    }

    #[gpui::test]
    fn pause_action_hits_daemon_endpoint(cx: &mut TestAppContext) {
        let (runtime, server) = daemon(cx);
        let status = cx.new(|_| StatusBar::new());
        let screen = cx.new(|cx| MainScreen::new(status.clone(), cx));
        screen.update(cx, |screen, cx| {
            screen._load = Some(Bridge::load(screen, cx, snapshot_of, fetch_snapshot));
        });
        drive(cx, |cx| screen.read_with(cx, |s, _| s.torrent_count() > 0));
        screen.update(cx, |screen, cx| {
            screen.selected = Some("3".to_owned());
            screen.act(RowAction::Pause, cx);
        });
        drive(cx, |cx| {
            screen.read_with(cx, |s, _| s._action.is_some() && s.action_error.is_none())
        });
        // Give the daemon call a moment to land, then count the hits.
        std::thread::sleep(Duration::from_millis(50));
        let hits = runtime
            .block_on(server.received_requests())
            .unwrap()
            .iter()
            .filter(|req| req.method.as_str() == "POST" && req.url.path() == "/torrents/3/pause")
            .count();
        assert_eq!(hits, 1, "pause must hit the daemon exactly once");
    }

    #[gpui::test]
    fn status_filter_hides_rows_that_do_not_match(cx: &mut TestAppContext) {
        let (_runtime, _server) = daemon(cx);
        let status = cx.new(|_| StatusBar::new());
        let screen = cx.new(|cx| MainScreen::new(status.clone(), cx));
        screen.update(cx, |screen, cx| {
            screen._load = Some(Bridge::load(screen, cx, snapshot_of, fetch_snapshot));
        });
        drive(cx, |cx| screen.read_with(cx, |s, _| s.torrent_count() > 0));
        // The fixture row reports no state, so only "All" keeps it.
        screen.update(cx, |screen, cx| screen.set_filter(StatusFilter::Live, cx));
        screen.read_with(cx, |s, _| assert!(s.visible_rows().is_empty()));
        screen.update(cx, |screen, cx| screen.set_filter(StatusFilter::All, cx));
        screen.read_with(cx, |s, _| assert_eq!(s.visible_rows().len(), 1));
    }

    const HASH_MAGNET: &str =
        "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=Example";

    /// Count the POSTs the daemon has seen on `/torrents` (adds, not the list GET).
    fn add_posts(runtime: &tokio::runtime::Runtime, server: &MockServer) -> usize {
        runtime
            .block_on(server.received_requests())
            .unwrap()
            .iter()
            .filter(|req| req.method.as_str() == "POST" && req.url.path() == "/torrents")
            .count()
    }

    #[gpui::test]
    fn bad_magnet_is_refused_without_a_request(cx: &mut TestAppContext) {
        let (runtime, server) = daemon(cx);
        let status = cx.new(|_| StatusBar::new());
        let screen = cx.new(|cx| MainScreen::new(status.clone(), cx));
        screen.update(cx, |screen, cx| screen.open_add(cx));
        let dialog = screen.read_with(cx, |s, _| s.add.clone()).unwrap();
        dialog.update(cx, |dialog, cx| {
            dialog.fill_for_test(cx, "https://example.com/not-a-magnet", "/data");
            dialog.submit(cx);
        });
        dialog.read_with(cx, |dialog, _| {
            assert_eq!(dialog.error(), Some("magnet link must start with magnet:?"));
        });
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(
            add_posts(&runtime, &server),
            0,
            "a refused magnet must send nothing"
        );
    }

    #[gpui::test]
    fn cancel_closes_the_dialog_without_a_request(cx: &mut TestAppContext) {
        let (runtime, server) = daemon(cx);
        let status = cx.new(|_| StatusBar::new());
        let screen = cx.new(|cx| MainScreen::new(status.clone(), cx));
        screen.update(cx, |screen, cx| screen.open_add(cx));
        let dialog = screen.read_with(cx, |s, _| s.add.clone()).unwrap();
        dialog.update(cx, |dialog, cx| {
            dialog.fill_for_test(cx, HASH_MAGNET, "/data");
            dialog.cancel(cx);
        });
        screen.read_with(cx, |s, _| {
            assert!(s.add.is_none(), "cancel must close the dialog")
        });
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(add_posts(&runtime, &server), 0, "cancel must send nothing");
    }

    #[gpui::test]
    fn valid_magnet_adds_exactly_once(cx: &mut TestAppContext) {
        let (runtime, server) = daemon(cx);
        cx.update(ToastStack::init);
        runtime.block_on(
            Mock::given(method("POST"))
                .and(path("/torrents"))
                .respond_with(ResponseTemplate::new(200))
                .mount(&server),
        );
        let status = cx.new(|_| StatusBar::new());
        let screen = cx.new(|cx| MainScreen::new(status.clone(), cx));
        screen.update(cx, |screen, cx| screen.open_add(cx));
        let dialog = screen.read_with(cx, |s, _| s.add.clone()).unwrap();
        dialog.update(cx, |dialog, cx| {
            dialog.fill_for_test(cx, HASH_MAGNET, "/data");
            dialog.submit(cx);
            // A second submit while the first is in flight must not send again.
            dialog.submit(cx);
        });
        drive(cx, |cx| screen.read_with(cx, |s, _| s.add.is_none()));
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(
            add_posts(&runtime, &server),
            1,
            "a valid magnet must add exactly once"
        );
    }

    #[gpui::test]
    fn a_torrent_file_is_posted_as_its_bytes_without_is_url(cx: &mut TestAppContext) {
        let (runtime, server) = daemon(cx);
        cx.update(ToastStack::init);
        // Only the exact shape counts: the file bytes, and no is_url query.
        runtime.block_on(
            Mock::given(method("POST"))
                .and(path("/torrents"))
                .and(wiremock::matchers::query_param_is_missing("is_url"))
                .and(wiremock::matchers::body_bytes(b"d8:announce0:e".as_slice()))
                .respond_with(ResponseTemplate::new(200))
                .expect(1)
                .mount(&server),
        );
        let status = cx.new(|_| StatusBar::new());
        let screen = cx.new(|cx| MainScreen::new(status.clone(), cx));
        screen.update(cx, |screen, cx| screen.open_add(cx));
        let dialog = screen.read_with(cx, |s, _| s.add.clone()).unwrap();
        dialog.update(cx, |dialog, cx| {
            dialog.fill_for_test(cx, "", "/data");
            dialog.set_file_for_test("ubuntu.torrent", b"d8:announce0:e");
            dialog.submit(cx);
        });
        drive(cx, |cx| screen.read_with(cx, |s, _| s.add.is_none()));
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(
            add_posts(&runtime, &server),
            1,
            "a .torrent file must be posted once"
        );
        runtime.block_on(server.verify());
    }

    /// WI-5578: a magnet add waits for the swarm; other calls must not queue behind it.
    #[gpui::test]
    fn a_slow_magnet_add_leaves_the_client_free(cx: &mut TestAppContext) {
        let (runtime, server) = daemon(cx);
        runtime.block_on(
            Mock::given(method("POST"))
                .and(path("/torrents"))
                .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(60)))
                .mount(&server),
        );
        let status = cx.new(|_| StatusBar::new());
        let screen = cx.new(|cx| MainScreen::new(status.clone(), cx));
        screen.update(cx, |screen, cx| screen.open_add(cx));
        let dialog = screen.read_with(cx, |s, _| s.add.clone()).unwrap();
        let magnet = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567";
        dialog.update(cx, |dialog, cx| {
            dialog.fill_for_test(cx, magnet, "/data");
            dialog.submit(cx);
        });
        drive(cx, |_| add_posts(&runtime, &server) == 1);
        // `drive` gives up after about 5 s, long before the add is answered.
        screen.update(cx, |screen, cx| {
            screen._load = Some(Bridge::load(screen, cx, snapshot_of, fetch_snapshot));
        });
        drive(cx, |cx| screen.read_with(cx, |s, _| s.torrent_count() > 0));
        assert!(screen.read_with(cx, |s, _| s.add.is_some()));
    }

    #[gpui::test]
    fn an_empty_list_uses_the_no_torrents_text(cx: &mut TestAppContext) {
        // The table is built with this constant; the text must say "no torrents".
        assert_eq!(NO_TORRENTS, "No torrents yet.");
        assert!(NO_TORRENTS.to_lowercase().contains("no torrents"));
        let _ = cx;
    }

    #[gpui::test]
    fn cancelled_delete_resets_file_choice_for_filtered_selection(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, runtime, server) = shortcut_screen(cx);
        cx_install_focus_keys(vcx);
        mount_posts(
            &runtime,
            &server,
            &["/torrents/4/forget", "/torrents/5/forget"],
        );
        screen.update(vcx, |s, cx| {
            let mut snapshot = s.snapshot.ready_value().unwrap().clone();
            for id in [4, 5] {
                let mut torrent = snapshot.torrents.torrents[0].clone();
                torrent.id = Some(id);
                torrent.name = Some(format!("linux-{id}"));
                snapshot.torrents.torrents.push(torrent);
            }
            snapshot.torrents.total = 3;
            s.snapshot = AsyncResource::ready(snapshot);
            s.select_row("3", cx);
        });

        press_in_delete_prompt(&screen, vcx, true, 2, "enter");
        screen.read_with(vcx, |s, _| {
            assert!(!s.delete_pending());
            assert!(s._action.is_none());
        });
        screen.update(vcx, |s, cx| s.set_query("Linux".to_owned(), cx));
        vcx.simulate_keystrokes("ctrl-a");
        vcx.simulate_keystrokes("delete");
        vcx.run_until_parked();
        screen.read_with(vcx, |s, _| {
            assert_eq!(s.marked_count(), 2);
            assert!(s.delete_pending());
            assert!(!s.delete_with_files);
        });
        focus_and_press(vcx, 3, "enter");
        drive_window(vcx, |cx| screen.read_with(cx, |s, _| !s.has_selection()));
        screen.read_with(vcx, |s, _| {
            assert!(!s.delete_pending());
            assert!(s.action_error.is_none());
            assert_eq!(s.marked_count(), 0);
            assert!(s.selected.is_none());
        });
        let requests = runtime.block_on(server.received_requests()).unwrap();
        let mut removals: Vec<_> = requests
            .iter()
            .map(|req| req.url.path())
            .filter(|path| path.ends_with("/delete") || path.ends_with("/forget"))
            .collect();
        removals.sort_unstable();
        assert_eq!(removals, ["/torrents/4/forget", "/torrents/5/forget"]);
    }

    #[gpui::test]
    fn refused_removal_preserves_selection_and_reports_daemon_reason(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, runtime, server) = shortcut_screen(cx);
        cx_install_focus_keys(vcx);
        runtime.block_on(
            Mock::given(method("POST"))
                .and(path("/torrents/3/forget"))
                .respond_with(ResponseTemplate::new(409).set_body_string("move in progress"))
                .mount(&server),
        );
        screen.update(vcx, |s, cx| s.select_row("3", cx));
        press_in_delete_prompt(&screen, vcx, false, 3, "enter");
        drive_window(vcx, |cx| {
            screen.read_with(cx, |s, _| s.action_error.is_some())
        });
        screen.read_with(vcx, |s, _| {
            assert_eq!(s.action_error.as_deref(), Some("move in progress"));
            assert_eq!(s.selected.as_deref(), Some("3"));
            assert!(!s.delete_pending());
        });
        assert_eq!(posts_to(&runtime, &server, "/torrents/3/forget"), 1);
        assert_eq!(posts_to(&runtime, &server, "/torrents/3/delete"), 0);
    }

    #[gpui::test]
    fn start_action_hits_daemon_endpoint(cx: &mut TestAppContext) {
        let (runtime, server) = daemon(cx);
        runtime.block_on(
            Mock::given(method("POST"))
                .and(path("/torrents/3/start"))
                .respond_with(ResponseTemplate::new(200))
                .mount(&server),
        );
        let status = cx.new(|_| StatusBar::new());
        let screen = cx.new(|cx| MainScreen::new(status.clone(), cx));
        screen.update(cx, |screen, cx| {
            screen._load = Some(Bridge::load(screen, cx, snapshot_of, fetch_snapshot));
        });
        drive(cx, |cx| screen.read_with(cx, |s, _| s.torrent_count() > 0));
        screen.update(cx, |screen, cx| {
            screen.selected = Some("3".to_owned());
            screen.act(RowAction::Start, cx);
        });
        drive(cx, |cx| {
            screen.read_with(cx, |s, _| s._action.is_some() && s.action_error.is_none())
        });
        std::thread::sleep(Duration::from_millis(50));
        let hits = runtime
            .block_on(server.received_requests())
            .unwrap()
            .iter()
            .filter(|req| req.method.as_str() == "POST" && req.url.path() == "/torrents/3/start")
            .count();
        assert_eq!(hits, 1, "start must hit the daemon exactly once");
    }

    // --- keyboard shortcuts: each test sends real keystrokes through the keymap ---

    fn drive_window(
        cx: &mut gpui::VisualTestContext,
        mut done: impl FnMut(&mut gpui::VisualTestContext) -> bool,
    ) {
        for _ in 0..500 {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("daemon reply never arrived");
    }

    /// A main screen in a window with the shortcuts bound, the snapshot loaded and row 3 shown.
    fn shortcut_screen(
        cx: &mut TestAppContext,
    ) -> (
        Entity<MainScreen>,
        gpui::VisualTestContext,
        tokio::runtime::Runtime,
        MockServer,
    ) {
        let (runtime, server) = daemon(cx);
        runtime.block_on(
            Mock::given(method("POST"))
                .and(path("/torrents/3/start"))
                .respond_with(ResponseTemplate::new(200))
                .mount(&server),
        );
        cx.update(|app| {
            fluent_core::Theme::init(app);
            fluent_layout::ModalStack::init(app);
            bind_keys(app);
        });
        let status = cx.new(|_| StatusBar::new());
        let (screen, mut vcx) = cx.add_window_view(|_, cx| MainScreen::new(status, cx));
        screen.update(&mut vcx, |screen, cx| {
            screen._load = Some(Bridge::load(screen, cx, snapshot_of, fetch_snapshot));
        });
        drive_window(&mut vcx, |cx| {
            screen.read_with(cx, |s, _| s.torrent_count() > 0)
        });
        (screen, vcx, runtime, server)
    }

    fn posts_to(runtime: &tokio::runtime::Runtime, server: &MockServer, route: &str) -> usize {
        std::thread::sleep(Duration::from_millis(50));
        runtime
            .block_on(server.received_requests())
            .unwrap()
            .iter()
            .filter(|req| req.method.as_str() == "POST" && req.url.path() == route)
            .count()
    }

    #[gpui::test]
    fn escape_closes_detail_with_focus_outside_the_table(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, _runtime, _server) = shortcut_screen(cx);
        screen.update(vcx, |screen, cx| {
            screen.selected = Some("3".to_owned());
            screen.open_detail(cx);
        });
        // Focus the screen root, as a click in the detail pane's tabs leaves it:
        // the table area's own key handler never sees this Escape.
        vcx.update(|window, cx| {
            let focus = screen.read(cx).focus.clone();
            window.focus(&focus, cx);
        });
        vcx.run_until_parked();
        screen.read_with(vcx, |s, _| assert!(s.detail_open));
        vcx.simulate_keystrokes("escape");
        screen.read_with(vcx, |s, _| {
            assert!(!s.detail_open, "Escape must close the pane")
        });
    }

    /// The live capture: click a detail tab with the mouse (Pieces, the last), then
    /// press Escape. The pane must close.
    #[gpui::test]
    fn escape_closes_detail_after_a_real_click_on_a_detail_tab(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, _runtime, _server) = shortcut_screen(cx);
        screen.update(vcx, |screen, cx| {
            screen.selected = Some("3".to_owned());
            screen.open_detail(cx);
        });
        vcx.run_until_parked_with_frame();
        let tab = vcx
            .debug_bounds("tab-5")
            .expect("the detail pane's Pieces tab was painted");
        let at = tab.center();
        vcx.simulate_mouse_down(at, MouseButton::Left, gpui::Modifiers::none());
        vcx.simulate_mouse_up(at, MouseButton::Left, gpui::Modifiers::none());
        vcx.run_until_parked_with_frame();
        let detail = screen.read_with(vcx, |s, _| s.detail.clone());
        detail.read_with(vcx, |pane, cx| {
            assert_eq!(pane.active_tab(cx), "pieces", "the click selects Pieces")
        });
        screen.read_with(vcx, |s, _| assert!(s.detail_open));
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked_with_frame();
        screen.read_with(vcx, |s, _| {
            assert!(
                !s.detail_open,
                "Escape after a tab click must close the pane"
            )
        });
    }

    #[gpui::test]
    fn escape_leaves_detail_open_while_a_dialog_owns_it(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, _runtime, _server) = shortcut_screen(cx);
        screen.update(vcx, |screen, cx| {
            screen.selected = Some("3".to_owned());
            screen.open_detail(cx);
        });
        vcx.simulate_keystrokes("ctrl-o");
        vcx.run_until_parked();
        vcx.simulate_keystrokes("escape");
        screen.read_with(vcx, |s, _| {
            assert!(s.add.is_none(), "Escape closes the dialog first");
            assert!(s.detail_open, "and leaves the detail pane open");
        });
    }

    #[gpui::test]
    fn ctrl_o_opens_the_add_dialog(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, _runtime, _server) = shortcut_screen(cx);
        screen.read_with(vcx, |s, _| assert!(s.add.is_none()));
        vcx.simulate_keystrokes("ctrl-o");
        screen.read_with(vcx, |s, _| assert!(s.add.is_some()));
    }

    #[gpui::test]
    fn add_dialog_escape_cancels_and_enter_submits_only_valid_input(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, runtime, server) = shortcut_screen(cx);
        vcx.update(|_, cx| ToastStack::init(cx));
        runtime.block_on(
            Mock::given(method("POST"))
                .and(path("/torrents"))
                .respond_with(ResponseTemplate::new(200))
                .mount(&server),
        );

        vcx.simulate_keystrokes("ctrl-o");
        let dialog = screen.read_with(vcx, |s, _| s.add.clone()).unwrap();
        vcx.run_until_parked();
        vcx.update(|window, cx| assert!(dialog.read(cx).magnet_focus(cx).is_focused(window)));
        vcx.simulate_keystrokes("enter");
        dialog.read_with(vcx, |dialog, _| assert!(dialog.error().is_some()));
        assert_eq!(posts_to(&runtime, &server, "/torrents"), 0);
        vcx.simulate_keystrokes("escape");
        screen.read_with(vcx, |s, _| assert!(s.add.is_none()));

        vcx.simulate_keystrokes("ctrl-o");
        let dialog = screen.read_with(vcx, |s, _| s.add.clone()).unwrap();
        dialog.update(vcx, |dialog, cx| {
            dialog.fill_for_test(cx, HASH_MAGNET, "/data");
        });
        vcx.simulate_keystrokes("enter");
        drive_window(vcx, |cx| screen.read_with(cx, |s, _| s.add.is_none()));
        assert_eq!(posts_to(&runtime, &server, "/torrents"), 1);
    }

    #[gpui::test]
    fn ctrl_v_with_a_magnet_opens_the_dialog_prefilled(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, _runtime, _server) = shortcut_screen(cx);
        vcx.update(|_, cx| {
            cx.write_clipboard(
                gpui::ClipboardKind::Standard,
                gpui::ClipboardItem::new_string(format!("  {HASH_MAGNET}\n")),
            )
        });
        vcx.simulate_keystrokes("ctrl-v");
        let dialog = screen.read_with(vcx, |s, _| s.add.clone()).unwrap();
        dialog.read_with(vcx, |dialog, cx| {
            assert_eq!(dialog.magnet_text(cx), HASH_MAGNET)
        });
    }

    #[gpui::test]
    fn ctrl_v_without_a_magnet_opens_nothing(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, _runtime, _server) = shortcut_screen(cx);
        vcx.update(|_, cx| {
            cx.write_clipboard(
                gpui::ClipboardKind::Standard,
                gpui::ClipboardItem::new_string("just some text".to_owned()),
            )
        });
        vcx.simulate_keystrokes("ctrl-v");
        screen.read_with(vcx, |s, _| assert!(s.add.is_none()));
    }

    /// What a command leaves behind on the screen, to compare a shortcut with the menu path.
    fn outcome(screen: &Entity<MainScreen>, vcx: &mut gpui::VisualTestContext) -> String {
        screen.read_with(vcx, |s, _| {
            format!(
                "add={} delete={} marked={} error={:?}",
                s.add_open(),
                s.delete_pending(),
                s.marked_count(),
                s.action_error
            )
        })
    }

    #[gpui::test]
    fn menu_commands_leave_the_same_state_as_their_shortcuts(cx: &mut TestAppContext) {
        let cases = [
            ("ctrl-o", MainCommand::Add, false),
            ("ctrl-a", MainCommand::SelectAll, false),
            ("delete", MainCommand::Delete, false),
            ("delete", MainCommand::Delete, true),
        ];
        for (keys, command, select) in cases {
            let (screen, ref mut vcx, _runtime, _server) = shortcut_screen(cx);
            if select {
                screen.update(vcx, |s, cx| s.select_row("3", cx));
            }
            vcx.simulate_keystrokes(keys);
            let by_shortcut = outcome(&screen, vcx);
            drop((screen, vcx));

            let (screen, ref mut vcx, _runtime, _server) = shortcut_screen(cx);
            if select {
                screen.update(vcx, |s, cx| s.select_row("3", cx));
            }
            screen.update(vcx, |s, cx| s.run(command, cx));
            assert_eq!(outcome(&screen, vcx), by_shortcut, "{keys} vs {command:?}");
        }
    }

    #[gpui::test]
    fn start_and_pause_commands_post_to_the_daemon(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, runtime, server) = shortcut_screen(cx);
        runtime.block_on(
            Mock::given(method("POST"))
                .and(path("/torrents/3/pause"))
                .respond_with(ResponseTemplate::new(200))
                .mount(&server),
        );
        screen.update(vcx, |s, cx| s.select_row("3", cx));
        screen.update(vcx, |s, cx| s.run(MainCommand::Start, cx));
        assert_eq!(posts_to(&runtime, &server, "/torrents/3/start"), 1);
        screen.update(vcx, |s, cx| s.run(MainCommand::Pause, cx));
        assert_eq!(posts_to(&runtime, &server, "/torrents/3/pause"), 1);
    }

    #[gpui::test]
    fn no_command_runs_while_the_add_dialog_is_open(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, _runtime, _server) = shortcut_screen(cx);
        screen.update(vcx, |s, cx| s.run(MainCommand::Add, cx));
        screen.update(vcx, |s, cx| s.run(MainCommand::SelectAll, cx));
        screen.read_with(vcx, |s, _| assert_eq!(s.marked_count(), 0));
    }

    #[gpui::test]
    fn delete_asks_before_removing_the_selection(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, runtime, server) = shortcut_screen(cx);
        vcx.simulate_keystrokes("delete");
        screen.read_with(vcx, |s, _| {
            assert_eq!(s.action_error.as_deref(), Some("Select a torrent first."));
            assert!(!s.delete_prompt);
        });
        screen.update(vcx, |s, cx| s.select_row("3", cx));
        vcx.simulate_keystrokes("delete");
        screen.read_with(vcx, |s, _| assert!(s.delete_prompt));
        assert_eq!(posts_to(&runtime, &server, "/torrents/3/delete"), 0);
    }

    #[gpui::test]
    fn delete_prompt_escape_and_bare_enter_send_nothing(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, runtime, server) = shortcut_screen(cx);
        screen.update(vcx, |s, cx| s.select_row("3", cx));
        for key in ["escape", "enter"] {
            vcx.simulate_keystrokes("delete");
            vcx.run_until_parked();
            screen.read_with(vcx, |s, _| assert!(s.delete_prompt));
            vcx.simulate_keystrokes(key);
            vcx.run_until_parked();
            screen.read_with(vcx, |s, _| assert!(!s.delete_prompt, "{key} closes"));
        }
        assert_eq!(posts_to(&runtime, &server, "/torrents/3/forget"), 0);
        assert_eq!(posts_to(&runtime, &server, "/torrents/3/delete"), 0);
    }

    #[gpui::test]
    fn closing_the_delete_prompt_returns_focus(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, _runtime, _server) = shortcut_screen(cx);
        cx_install_focus_keys(vcx);
        screen.update(vcx, |s, cx| s.select_row("3", cx));
        vcx.run_until_parked_with_frame();
        // The first Tab stop inside the screen.
        vcx.simulate_keystrokes("tab");
        vcx.run_until_parked_with_frame();
        let before = vcx.update(|window, cx| window.focused(cx)).expect("focus");
        let root = screen.read_with(vcx, |s, _| s.focus.clone());
        assert!(before != root, "Tab must move off the screen root");
        screen.update(vcx, |s, cx| s.run(MainCommand::Delete, cx));
        vcx.run_until_parked_with_frame();
        vcx.update(|window, _| assert!(!before.is_focused(window)));
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked_with_frame();
        vcx.update(|window, _| assert!(before.is_focused(window)));
    }

    /// Open the prompt and Tab to a control: 1 is the files switch, 2 is
    /// Cancel and 3 is Remove.
    fn press_in_delete_prompt(
        screen: &Entity<MainScreen>,
        vcx: &mut gpui::VisualTestContext,
        with_files: bool,
        tabs: usize,
        key: &'static str,
    ) {
        vcx.simulate_keystrokes("delete");
        vcx.run_until_parked();
        screen.update(vcx, |s, cx| {
            s.delete_with_files = with_files;
            cx.notify();
        });
        focus_and_press(vcx, tabs, key);
    }

    fn focus_and_press(vcx: &mut gpui::VisualTestContext, tabs: usize, key: &'static str) {
        for _ in 0..tabs {
            vcx.simulate_keystrokes("tab");
            vcx.run_until_parked();
        }
        vcx.simulate_keystrokes(key);
        // gpui clicks a focused element when the key is released.
        vcx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse(key).unwrap(),
            scan_code: None,
        });
        vcx.run_until_parked();
    }

    #[gpui::test]
    fn enter_and_space_on_cancel_send_nothing(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, runtime, server) = shortcut_screen(cx);
        cx_install_focus_keys(vcx);
        screen.update(vcx, |s, cx| s.select_row("3", cx));
        for with_files in [false, true] {
            for key in ["enter", "space"] {
                press_in_delete_prompt(&screen, vcx, with_files, 2, key);
                screen.read_with(vcx, |s, _| assert!(!s.delete_prompt, "{key} closes"));
            }
        }
        for route in ["forget", "delete", "pause", "start"] {
            let route = format!("/torrents/3/{route}");
            assert_eq!(posts_to(&runtime, &server, &route), 0, "{route}");
        }
    }

    fn enter_on_remove_confirms(cx: &mut TestAppContext, with_files: bool, route: &str) {
        let (screen, ref mut vcx, runtime, server) = shortcut_screen(cx);
        runtime.block_on(
            Mock::given(method("POST"))
                .and(path(route))
                .respond_with(ResponseTemplate::new(200))
                .mount(&server),
        );
        cx_install_focus_keys(vcx);
        screen.update(vcx, |s, cx| s.select_row("3", cx));
        press_in_delete_prompt(&screen, vcx, with_files, 3, "enter");
        drive_window(vcx, |cx| screen.read_with(cx, |s, _| !s.has_selection()));
        assert_eq!(posts_to(&runtime, &server, route), 1, "{route}");
    }

    #[gpui::test]
    fn enter_on_remove_forgets_the_torrent(cx: &mut TestAppContext) {
        enter_on_remove_confirms(cx, false, "/torrents/3/forget");
    }

    #[gpui::test]
    fn enter_on_remove_deletes_the_files_too(cx: &mut TestAppContext) {
        enter_on_remove_confirms(cx, true, "/torrents/3/delete");
    }

    fn cx_install_focus_keys(vcx: &mut gpui::VisualTestContext) {
        vcx.update(|_, app| fluent_primitives::install_focus_keybindings(app));
    }

    #[gpui::test]
    fn space_pauses_the_selected_torrent(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, runtime, server) = shortcut_screen(cx);
        screen.update(vcx, |s, cx| s.select_row("3", cx));
        vcx.simulate_keystrokes("space");
        drive_window(vcx, |cx| screen.read_with(cx, |s, _| s._action.is_some()));
        // The fixture row is not paused, so Space pauses it.
        assert_eq!(posts_to(&runtime, &server, "/torrents/3/pause"), 1);
        assert_eq!(posts_to(&runtime, &server, "/torrents/3/start"), 0);
    }

    #[gpui::test]
    fn ctrl_a_marks_every_visible_row(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, _runtime, _server) = shortcut_screen(cx);
        vcx.simulate_keystrokes("ctrl-a");
        screen.read_with(vcx, |s, _| assert_eq!(s.marked_count(), 1));
        // Picking a row again drops the marks.
        screen.update(vcx, |s, cx| s.select_row("3", cx));
        screen.read_with(vcx, |s, _| assert_eq!(s.marked_count(), 0));
    }

    #[gpui::test]
    fn the_filter_box_narrows_the_rows(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, _runtime, _server) = shortcut_screen(cx);
        screen.update(vcx, |s, cx| s.set_query("EXAM".to_owned(), cx));
        screen.read_with(vcx, |s, _| assert_eq!(s.visible_rows().len(), 1));
        screen.update(vcx, |s, cx| s.set_query("nomatch".to_owned(), cx));
        screen.read_with(vcx, |s, _| assert!(s.visible_rows().is_empty()));
    }

    #[gpui::test]
    fn f5_asks_the_daemon_for_a_fresh_snapshot(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, runtime, server) = shortcut_screen(cx);
        let gets = |runtime: &tokio::runtime::Runtime, server: &MockServer| {
            runtime
                .block_on(server.received_requests())
                .unwrap()
                .iter()
                .filter(|req| req.method.as_str() == "GET" && req.url.path() == "/torrents")
                .count()
        };
        let before = gets(&runtime, &server);
        screen.update(vcx, |s, _| s._load = None);
        vcx.simulate_keystrokes("f5");
        screen.read_with(vcx, |s, _| assert!(s._load.is_some()));
        drive_window(vcx, |_| gets(&runtime, &server) > before);
    }

    fn with_state(id: u64, state: TorrentState) -> Torrent {
        let mut torrent = row(&format!("t{id}"), 1);
        torrent.id = Some(id);
        torrent.stats.as_mut().unwrap().state = Some(state);
        torrent
    }

    #[test]
    fn state_badge_labels_are_title_cased() {
        let mut seeding = with_state(1, TorrentState::Live);
        seeding.stats.as_mut().unwrap().finished = true;
        assert_eq!(state_of(&seeding), "Seeding");
        assert_eq!(state_of(&with_state(2, TorrentState::Live)), "Downloading");
        assert_eq!(state_of(&with_state(3, TorrentState::Paused)), "Paused");
        assert_eq!(state_of(&with_state(4, TorrentState::Error)), "Error");
        assert_eq!(state_of(&row("none", 1)), "—");
        let checking = state_of(&with_state(5, TorrentState::Initializing));
        assert!(checking.starts_with(char::is_uppercase), "{checking}");
    }

    #[test]
    fn menu_items_follow_the_state_of_the_targets() {
        let live = with_state(1, TorrentState::Live);
        let paused = with_state(2, TorrentState::Paused);
        let starting = with_state(3, TorrentState::Initializing);

        let running = MenuAvailability::of(&[&live]);
        assert!(!running.start, "Start is greyed while running");
        assert!(running.stop && running.recheck && running.delete && running.copy);

        let stopped = MenuAvailability::of(&[&paused]);
        assert!(stopped.start && !stopped.stop);

        let mixed = MenuAvailability::of(&[&live, &paused]);
        assert!(mixed.start && mixed.stop, "a mixed selection allows both");

        assert!(!MenuAvailability::of(&[&starting]).recheck);

        let mut missing = with_state(4, TorrentState::Error);
        missing.name = Some("missingFiles".to_owned());
        assert!(MenuAvailability::of(&[&missing]).edit);

        let none = MenuAvailability::of(&[]);
        assert!(!(none.start || none.stop || none.recheck || none.category || none.copy));
        assert!(!none.delete);
    }

    #[gpui::test]
    fn set_location_success_closes_the_dialog(cx: &mut TestAppContext) {
        let (runtime, server) = daemon(cx);
        runtime.block_on(
            Mock::given(method("POST"))
                .and(path("/torrents/3/set_location"))
                .and(wiremock::matchers::body_json(serde_json::json!({
                    "location": "/new/place"
                })))
                .respond_with(ResponseTemplate::new(200))
                .expect(1)
                .mount(&server),
        );
        let status = cx.new(|_| StatusBar::new());
        let screen = cx.new(|cx| MainScreen::new(status, cx));
        screen.update(cx, |screen, cx| {
            screen._load = Some(Bridge::load(screen, cx, snapshot_of, fetch_snapshot));
        });
        drive(cx, |cx| screen.read_with(cx, |s, _| s.torrent_count() > 0));
        screen.update(cx, |screen, cx| {
            screen.select_row("3", cx);
            screen.open_torrent_edit(TorrentEditKind::Location, cx);
            let dialog = screen.torrent_edit.clone().unwrap();
            screen.send_torrent_edit(
                dialog,
                TorrentEditKind::Location,
                "/new/place".to_owned(),
                cx,
            );
        });
        drive(cx, |cx| {
            screen.read_with(cx, |s, _| s.torrent_edit.is_none())
        });
        runtime.block_on(server.verify());
    }

    #[gpui::test]
    fn set_location_409_stays_in_the_dialog(cx: &mut TestAppContext) {
        let (runtime, server) = daemon(cx);
        runtime.block_on(
            Mock::given(method("POST"))
                .and(path("/torrents/3/set_location"))
                .respond_with(
                    ResponseTemplate::new(409)
                        .set_body_string("cross-device move is not supported"),
                )
                .expect(1)
                .mount(&server),
        );
        let status = cx.new(|_| StatusBar::new());
        let screen = cx.new(|cx| MainScreen::new(status, cx));
        screen.update(cx, |screen, cx| {
            screen._load = Some(Bridge::load(screen, cx, snapshot_of, fetch_snapshot));
        });
        drive(cx, |cx| screen.read_with(cx, |s, _| s.torrent_count() > 0));
        screen.update(cx, |screen, cx| {
            screen.select_row("3", cx);
            screen.open_torrent_edit(TorrentEditKind::Location, cx);
            let dialog = screen.torrent_edit.clone().unwrap();
            screen.send_torrent_edit(dialog, TorrentEditKind::Location, "/other".to_owned(), cx);
        });
        drive(cx, |cx| {
            screen.read_with(cx, |screen, cx| {
                screen.torrent_edit.as_ref().is_some_and(|dialog| {
                    dialog.read(cx).error.as_deref() == Some("cross-device move is not supported")
                })
            })
        });
        runtime.block_on(server.verify());
    }

    fn with_flags(id: u64, flags: rtbit_client::TorrentFlags) -> Torrent {
        let mut torrent = with_state(id, TorrentState::Live);
        torrent.flags = Some(flags);
        torrent
    }

    #[test]
    fn toggles_turn_on_unless_every_target_has_them_on() {
        let on = rtbit_client::TorrentFlags {
            sequential: true,
            ..Default::default()
        };
        let a = with_flags(1, on);
        let b = with_flags(2, Default::default());
        let toggle = MenuCommand::Toggle(TorrentToggle::Sequential);
        // Mixed: checkbox clear, the command turns it on everywhere.
        assert!(!toggle_checked(&[&a, &b], TorrentToggle::Sequential));
        assert_eq!(
            menu_jobs(&[&a, &b], &toggle),
            vec![
                (1, Job::Toggle(TorrentToggle::Sequential, true)),
                (2, Job::Toggle(TorrentToggle::Sequential, true))
            ]
        );
        // All on: checked, and the command turns it off.
        let c = with_flags(3, on);
        assert!(toggle_checked(&[&a, &c], TorrentToggle::Sequential));
        assert_eq!(
            menu_jobs(&[&a, &c], &toggle),
            vec![
                (1, Job::Toggle(TorrentToggle::Sequential, false)),
                (3, Job::Toggle(TorrentToggle::Sequential, false))
            ]
        );
        // No flags from an older daemon: unchecked.
        assert!(!toggle_checked(
            &[&with_state(4, TorrentState::Live)],
            TorrentToggle::Sequential
        ));
    }

    #[test]
    fn queue_moves_keep_the_selection_in_order() {
        let at = |id, queue_position| {
            with_flags(
                id,
                rtbit_client::TorrentFlags {
                    queue_position,
                    ..Default::default()
                },
            )
        };
        let (a, b, c) = (at(1, 5), at(2, 1), at(3, 3));
        let targets = [&a, &b, &c];
        let ids = |movement| -> Vec<u64> {
            menu_jobs(&targets, &MenuCommand::Queue(movement))
                .into_iter()
                .map(|(id, job)| {
                    assert_eq!(job, Job::Queue(movement));
                    id
                })
                .collect()
        };
        assert_eq!(ids(QueueMove::Up), [2, 3, 1]);
        assert_eq!(ids(QueueMove::Bottom), [2, 3, 1]);
        assert_eq!(ids(QueueMove::Down), [1, 3, 2]);
        assert_eq!(ids(QueueMove::Top), [1, 3, 2]);
        assert_eq!(
            menu_jobs(&targets, &MenuCommand::Reannounce).len(),
            3,
            "reannounce goes to every target"
        );
    }

    #[test]
    fn export_names_and_folders() {
        let mut odd = row("a/b:c?", 1);
        assert_eq!(export_file_name(&odd), "a_b_c_.torrent");
        odd.name = Some("..".to_owned());
        odd.info_hash = "abcd".to_owned();
        assert_eq!(export_file_name(&odd), "abcd.torrent");

        let mut one = row("one", 1);
        one.output_folder = "/d/x".to_owned();
        let mut two = row("two", 1);
        two.output_folder = "/d/x".to_owned();
        let mut three = row("three", 1);
        three.output_folder = "/d/y".to_owned();
        assert_eq!(distinct_folders(&[&one, &two, &three]), ["/d/x", "/d/y"]);
        assert!(distinct_folders(&[&row("none", 1)]).is_empty());
    }

    #[test]
    fn copy_info_hash_lists_every_target() {
        let one = row("aaa", 1);
        let two = row("bbb", 1);
        assert_eq!(
            copy_text(&[&one, &two], &MenuCommand::CopyInfoHash).unwrap(),
            "aaa\nbbb"
        );
    }

    #[test]
    fn every_torrent_palette_entry_maps_to_a_command() {
        for item in crate::widgets::command_palette::default_items()
            .iter()
            .filter(|item| item.category == "Torrent")
        {
            assert!(palette_command(item.id).is_some(), "{}", item.id);
        }
        assert_eq!(palette_command("refresh"), None);
    }

    #[test]
    fn menu_jobs_cover_only_the_targets_a_command_applies_to() {
        let live = with_state(1, TorrentState::Live);
        let paused = with_state(2, TorrentState::Paused);
        let targets = [&live, &paused];
        assert_eq!(
            menu_jobs(&targets, &MenuCommand::Start),
            vec![(2, Job::Row(RowAction::Start))]
        );
        assert_eq!(
            menu_jobs(&targets, &MenuCommand::Stop),
            vec![(1, Job::Row(RowAction::Pause))]
        );
        assert_eq!(
            menu_jobs(&targets, &MenuCommand::Recheck),
            vec![(1, Job::Recheck), (2, Job::Recheck)]
        );
        assert_eq!(
            menu_jobs(&targets, &MenuCommand::SetCategory(Some("tv".to_owned()))),
            vec![
                (1, Job::Category(Some("tv".to_owned()))),
                (2, Job::Category(Some("tv".to_owned())))
            ]
        );
        assert!(menu_jobs(&targets, &MenuCommand::CopyName).is_empty());
    }

    #[test]
    fn copy_text_builds_magnets_and_names_per_target() {
        let mut one = row("My Show.S01", 1);
        one.info_hash = "abc123".to_owned();
        let two = row("plain", 1);
        assert_eq!(
            copy_text(&[&one], &MenuCommand::CopyMagnet).unwrap(),
            "magnet:?xt=urn:btih:abc123&dn=My%20Show.S01"
        );
        assert_eq!(
            copy_text(&[&one, &two], &MenuCommand::CopyName).unwrap(),
            "My Show.S01\nplain"
        );
        assert_eq!(copy_text(&[], &MenuCommand::CopyName), None);
    }

    #[gpui::test]
    fn right_click_selects_the_row_and_opens_the_menu(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, _runtime, _server) = shortcut_screen(cx);
        vcx.run_until_parked();
        let (position, id) = screen.read_with(vcx, |s, _| {
            let geometry = s.table_geometry.get();
            (geometry.row_origin(0), row_id(s.visible_rows()[0]))
        });
        // `row_origin` sits a row below the row's top; step back into the row.
        let inside = gpui::point(position.x, position.y - px(10.0));
        vcx.simulate_mouse_move(inside, None, gpui::Modifiers::default());
        vcx.simulate_mouse_down(inside, MouseButton::Right, gpui::Modifiers::default());
        vcx.run_until_parked();
        screen.read_with(vcx, |s, _| {
            assert_eq!(s.selected.as_deref(), Some(id.as_str()));
            assert!(s.menu.is_some(), "right click must open the menu");
        });
    }

    #[gpui::test]
    fn shift_f10_opens_the_menu_for_the_selection(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, _runtime, _server) = shortcut_screen(cx);
        vcx.simulate_keystrokes("shift-f10");
        screen.read_with(vcx, |s, _| {
            assert!(s.menu.is_none());
            assert_eq!(s.action_error.as_deref(), Some("Select a torrent first."));
        });
        screen.update(vcx, |s, cx| s.select_row("3", cx));
        vcx.simulate_keystrokes("shift-f10");
        screen.read_with(vcx, |s, _| assert!(s.menu.is_some()));
    }

    /// Mount the context-menu routes and select the fixture row.
    fn menu_screen(
        cx: &mut TestAppContext,
    ) -> (
        Entity<MainScreen>,
        gpui::VisualTestContext,
        tokio::runtime::Runtime,
        MockServer,
    ) {
        let (screen, mut vcx, runtime, server) = shortcut_screen(cx);
        for route in ["/torrents/3/recheck", "/torrents/3/set_category"] {
            runtime.block_on(
                Mock::given(method("POST"))
                    .and(path(route))
                    .respond_with(ResponseTemplate::new(200).set_body_raw("{}", "application/json"))
                    .mount(&server),
            );
        }
        vcx.update(|_, cx| ToastStack::init(cx));
        set_state(&screen, &mut vcx, TorrentState::Live);
        screen.update(&mut vcx, |s, cx| s.select_row("3", cx));
        (screen, vcx, runtime, server)
    }

    fn set_state(
        screen: &Entity<MainScreen>,
        vcx: &mut gpui::VisualTestContext,
        state: TorrentState,
    ) {
        screen.update(vcx, |s, _| {
            let mut snapshot = s.snapshot.value().unwrap().clone();
            snapshot.torrents.torrents[0]
                .stats
                .get_or_insert_with(Default::default)
                .state = Some(state);
            s.snapshot = AsyncResource::ready(snapshot);
        });
    }

    fn run_menu(
        screen: &Entity<MainScreen>,
        vcx: &mut gpui::VisualTestContext,
        command: MenuCommand,
    ) {
        screen.update(vcx, |s, cx| s.run_menu_command(command, cx));
    }

    fn mount_posts(runtime: &tokio::runtime::Runtime, server: &MockServer, routes: &[&str]) {
        for route in routes {
            runtime.block_on(
                Mock::given(method("POST"))
                    .and(path(*route))
                    .respond_with(ResponseTemplate::new(200).set_body_raw("{}", "application/json"))
                    .mount(server),
            );
        }
    }

    #[gpui::test]
    fn menu_toggles_post_to_the_native_routes(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, runtime, server) = menu_screen(cx);
        mount_posts(
            &runtime,
            &server,
            &[
                "/torrents/3/sequential",
                "/torrents/3/first_last_piece",
                "/torrents/3/force_start",
                "/torrents/3/super_seeding",
            ],
        );
        for (toggle, route) in [
            (TorrentToggle::Sequential, "/torrents/3/sequential"),
            (
                TorrentToggle::FirstLastPiece,
                "/torrents/3/first_last_piece",
            ),
            (TorrentToggle::ForceStart, "/torrents/3/force_start"),
            (TorrentToggle::SuperSeeding, "/torrents/3/super_seeding"),
        ] {
            run_menu(&screen, vcx, MenuCommand::Toggle(toggle));
            drive_window(vcx, |cx| screen.read_with(cx, |s, _| s._action.is_some()));
            assert_eq!(posts_to(&runtime, &server, route), 1, "{route}");
        }
        let bodies: Vec<serde_json::Value> = runtime
            .block_on(server.received_requests())
            .unwrap()
            .iter()
            .filter(|req| req.url.path() == "/torrents/3/sequential")
            .map(|req| serde_json::from_slice(&req.body).unwrap())
            .collect();
        assert_eq!(bodies, [serde_json::json!({ "enabled": true })]);
    }

    #[gpui::test]
    fn menu_reannounce_and_queue_post_to_the_daemon(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, runtime, server) = menu_screen(cx);
        mount_posts(
            &runtime,
            &server,
            &["/torrents/3/reannounce", "/torrents/3/queue/top"],
        );
        run_menu(&screen, vcx, MenuCommand::Reannounce);
        drive_window(vcx, |cx| screen.read_with(cx, |s, _| s._action.is_some()));
        assert_eq!(posts_to(&runtime, &server, "/torrents/3/reannounce"), 1);
        run_menu(&screen, vcx, MenuCommand::Queue(QueueMove::Top));
        drive_window(vcx, |cx| screen.read_with(cx, |s, _| s._action.is_some()));
        assert_eq!(posts_to(&runtime, &server, "/torrents/3/queue/top"), 1);
    }

    #[gpui::test]
    fn open_folder_is_refused_for_a_remote_daemon(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, _runtime, _server) = menu_screen(cx);
        run_menu(&screen, vcx, MenuCommand::OpenFolder);
        let error = screen.read_with(vcx, |s, _| s.action_error.clone());
        assert!(error.unwrap().contains("local engine"));
    }

    #[gpui::test]
    fn menu_stop_pauses_the_selection(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, runtime, server) = menu_screen(cx);
        run_menu(&screen, vcx, MenuCommand::Stop);
        drive_window(vcx, |cx| screen.read_with(cx, |s, _| s._action.is_some()));
        assert_eq!(posts_to(&runtime, &server, "/torrents/3/pause"), 1);
    }

    #[gpui::test]
    fn menu_start_is_a_no_op_while_running(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, runtime, server) = menu_screen(cx);
        run_menu(&screen, vcx, MenuCommand::Start);
        assert_eq!(posts_to(&runtime, &server, "/torrents/3/start"), 0);
    }

    #[gpui::test]
    fn menu_start_resumes_a_paused_selection(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, runtime, server) = menu_screen(cx);
        set_state(&screen, vcx, TorrentState::Paused);
        run_menu(&screen, vcx, MenuCommand::Start);
        drive_window(vcx, |cx| screen.read_with(cx, |s, _| s._action.is_some()));
        assert_eq!(posts_to(&runtime, &server, "/torrents/3/start"), 1);
    }

    #[gpui::test]
    fn menu_recheck_posts_to_the_daemon(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, runtime, server) = menu_screen(cx);
        run_menu(&screen, vcx, MenuCommand::Recheck);
        drive_window(vcx, |cx| screen.read_with(cx, |s, _| s._action.is_some()));
        assert_eq!(posts_to(&runtime, &server, "/torrents/3/recheck"), 1);
    }

    #[gpui::test]
    fn menu_set_category_sends_the_category(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, runtime, server) = menu_screen(cx);
        run_menu(
            &screen,
            vcx,
            MenuCommand::SetCategory(Some("movies".to_owned())),
        );
        drive_window(vcx, |cx| screen.read_with(cx, |s, _| s._action.is_some()));
        assert_eq!(posts_to(&runtime, &server, "/torrents/3/set_category"), 1);
        let body: serde_json::Value = runtime
            .block_on(server.received_requests())
            .unwrap()
            .iter()
            .find(|req| req.url.path() == "/torrents/3/set_category")
            .map(|req| serde_json::from_slice(&req.body).unwrap())
            .unwrap();
        assert_eq!(body, serde_json::json!({ "category": "movies" }));
    }

    #[gpui::test]
    fn menu_copy_commands_fill_the_clipboard(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, _runtime, _server) = menu_screen(cx);
        run_menu(&screen, vcx, MenuCommand::CopyName);
        let copied = vcx
            .update(|_, cx| cx.read_clipboard(gpui::ClipboardKind::Standard))
            .and_then(|item| item.text());
        assert_eq!(copied.as_deref(), Some("example"));
        run_menu(&screen, vcx, MenuCommand::CopyMagnet);
        let copied = vcx
            .update(|_, cx| cx.read_clipboard(gpui::ClipboardKind::Standard))
            .and_then(|item| item.text());
        assert!(copied.unwrap().starts_with("magnet:?xt=urn:btih:"));
    }

    #[gpui::test]
    fn menu_delete_asks_before_removing(cx: &mut TestAppContext) {
        let (screen, ref mut vcx, runtime, server) = menu_screen(cx);
        run_menu(&screen, vcx, MenuCommand::Delete);
        screen.read_with(vcx, |s, _| assert!(s.delete_prompt));
        assert_eq!(posts_to(&runtime, &server, "/torrents/3/delete"), 0);
    }

    // ── delete toggle: forget vs delete ──────────────────────────────

    #[gpui::test]
    fn forget_torrent_when_delete_files_is_off(cx: &mut TestAppContext) {
        let (runtime, server) = daemon(cx);
        runtime.block_on(
            Mock::given(method("POST"))
                .and(path("/torrents/3/forget"))
                .respond_with(ResponseTemplate::new(200))
                .mount(&server),
        );
        let status = cx.new(|_| StatusBar::new());
        let screen = cx.new(|cx| MainScreen::new(status, cx));
        screen.update(cx, |screen, cx| {
            screen._load = Some(Bridge::load(screen, cx, snapshot_of, fetch_snapshot));
        });
        drive(cx, |cx| screen.read_with(cx, |s, _| s.torrent_count() > 0));
        screen.update(cx, |screen, cx| {
            screen.select_row("3", cx);
            screen.delete_with_files = false;
            confirm_delete_with_flag(screen, cx);
        });
        drive(cx, |cx| screen.read_with(cx, |s, _| s.selected.is_none()));
        assert_eq!(posts_to(&runtime, &server, "/torrents/3/forget"), 1);
        assert_eq!(posts_to(&runtime, &server, "/torrents/3/delete"), 0);
    }

    #[gpui::test]
    fn delete_prompt_defaults_to_safe(cx: &mut TestAppContext) {
        let (_runtime, _server) = daemon(cx);
        let status = cx.new(|_| StatusBar::new());
        let screen = cx.new(|cx| MainScreen::new(status, cx));
        screen.update(cx, |screen, cx| {
            screen._load = Some(Bridge::load(screen, cx, snapshot_of, fetch_snapshot));
        });
        drive(cx, |cx| screen.read_with(cx, |s, _| s.torrent_count() > 0));
        screen.update(cx, |screen, cx| {
            screen.select_row("3", cx);
            screen.request(RowAction::Delete, cx);
        });
        screen.read_with(cx, |s, _| {
            assert!(s.delete_prompt, "delete must show the prompt");
            assert!(!s.delete_with_files, "default is safe: no file deletion");
        });
    }

    // ── category sidebar ─────────────────────────────────────────────

    #[gpui::test]
    fn defined_categories_appear_in_sidebar(cx: &mut TestAppContext) {
        let (_runtime, _server) = daemon(cx);
        let status = cx.new(|_| StatusBar::new());
        let screen = cx.new(|cx| MainScreen::new(status, cx));
        screen.update(cx, |screen, cx| {
            screen._load = Some(Bridge::load(screen, cx, snapshot_of, fetch_snapshot));
        });
        drive(cx, |cx| screen.read_with(cx, |s, _| s.torrent_count() > 0));
        screen.update(cx, |screen, _| {
            screen.defined_categories = vec![
                rtbit_client::Category {
                    name: "movies".into(),
                    save_path: Some("/data/movies".into()),
                    download_path: None,
                    ratio_limit: None,
                    seeding_time_limit: None,
                    inactive_seeding_time_limit: None,
                    share_limit_action: None,
                },
                rtbit_client::Category {
                    name: "tv".into(),
                    save_path: None,
                    download_path: None,
                    ratio_limit: None,
                    seeding_time_limit: None,
                    inactive_seeding_time_limit: None,
                    share_limit_action: None,
                },
            ];
        });
        screen.read_with(cx, |screen, _| {
            let cat_counts: Vec<_> = screen
                .defined_categories
                .iter()
                .map(|c| {
                    let count = screen
                        .visible_rows()
                        .iter()
                        .filter(|t| t.category.as_deref() == Some(&c.name))
                        .count();
                    (c.name.as_str(), count)
                })
                .collect();
            assert_eq!(cat_counts, vec![("movies", 1), ("tv", 0)]);
        });
    }

    #[gpui::test]
    fn refresh_categories_loads_from_daemon(cx: &mut TestAppContext) {
        let (runtime, server) = daemon(cx);
        let categories_json = serde_json::json!({
            "movies": {
                "name": "movies",
                "save_path": "/data/movies"
            },
            "tv": {
                "name": "tv"
            }
        });
        runtime.block_on(
            Mock::given(method("GET"))
                .and(path("/torrents/categories"))
                .respond_with(ResponseTemplate::new(200).set_body_json(categories_json))
                .mount(&server),
        );
        let status = cx.new(|_| StatusBar::new());
        let screen = cx.new(|cx| MainScreen::new(status, cx));
        screen.update(cx, |screen, cx| {
            screen._load = Some(Bridge::load(screen, cx, snapshot_of, fetch_snapshot));
        });
        drive(cx, |cx| screen.read_with(cx, |s, _| s.torrent_count() > 0));
        screen.update(cx, |screen, cx| screen.refresh_categories(cx));
        drive(cx, |cx| {
            screen.read_with(cx, |s, _| !s.defined_categories.is_empty())
        });
        screen.read_with(cx, |s, _| {
            let names: Vec<_> = s
                .defined_categories
                .iter()
                .map(|c| c.name.as_str())
                .collect();
            assert_eq!(names, vec!["movies", "tv"]);
            assert_eq!(
                s.defined_categories[0].save_path.as_deref(),
                Some("/data/movies")
            );
        });
    }

    // ── category delete ──────────────────────────────────────────────

    #[gpui::test]
    fn delete_category_hits_daemon(cx: &mut TestAppContext) {
        let (runtime, server) = daemon(cx);
        runtime.block_on(
            Mock::given(method("DELETE"))
                .and(path("/torrents/categories/movies"))
                .respond_with(ResponseTemplate::new(200))
                .mount(&server),
        );
        runtime.block_on(
            Mock::given(method("GET"))
                .and(path("/torrents/categories"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
                .mount(&server),
        );
        let status = cx.new(|_| StatusBar::new());
        let screen = cx.new(|cx| MainScreen::new(status, cx));
        screen.update(cx, |screen, cx| {
            screen._load = Some(Bridge::load(screen, cx, snapshot_of, fetch_snapshot));
        });
        drive(cx, |cx| screen.read_with(cx, |s, _| s.torrent_count() > 0));
        screen.update(cx, |screen, cx| {
            screen.defined_categories = vec![rtbit_client::Category {
                name: "movies".into(),
                save_path: None,
                download_path: None,
                ratio_limit: None,
                seeding_time_limit: None,
                inactive_seeding_time_limit: None,
                share_limit_action: None,
            }];
            screen.delete_category("movies".to_owned(), cx);
        });
        drive(cx, |cx| {
            screen.read_with(cx, |s, _| s.defined_categories.is_empty())
        });
    }

    // ── add dialog category picker ───────────────────────────────────

    #[gpui::test]
    fn add_dialog_receives_categories(cx: &mut TestAppContext) {
        let categories = vec![
            rtbit_client::Category {
                name: "movies".into(),
                save_path: Some("/data/movies".into()),
                download_path: None,
                ratio_limit: None,
                seeding_time_limit: None,
                inactive_seeding_time_limit: None,
                share_limit_action: None,
            },
            rtbit_client::Category {
                name: "tv".into(),
                save_path: None,
                download_path: None,
                ratio_limit: None,
                seeding_time_limit: None,
                inactive_seeding_time_limit: None,
                share_limit_action: None,
            },
        ];
        let dialog = cx.new(|cx| {
            use crate::screens::add_dialog::AddDialog;
            AddDialog::with_categories(categories, cx)
        });
        dialog.read_with(cx, |d, _| {
            assert_eq!(d.categories.len(), 2);
            assert_eq!(d.categories[0].name, "movies");
        });
    }

    #[gpui::test]
    fn add_dialog_select_category_fills_save_path(cx: &mut TestAppContext) {
        let categories = vec![rtbit_client::Category {
            name: "movies".into(),
            save_path: Some("/data/movies".into()),
            download_path: None,
            ratio_limit: None,
            seeding_time_limit: None,
            inactive_seeding_time_limit: None,
            share_limit_action: None,
        }];
        let dialog = cx.new(|cx| {
            use crate::screens::add_dialog::AddDialog;
            AddDialog::with_categories(categories, cx)
        });
        dialog.update(cx, |d, cx| d.select_category("movies", cx));
        dialog.read_with(cx, |d, cx| {
            assert_eq!(d.category.read(cx).text(), "movies");
            assert_eq!(d.save_path.read(cx).text(), "/data/movies");
            assert_eq!(d.category_save_path_hint.as_deref(), Some("/data/movies"));
        });
    }

    // ── add dialog file preview ──────────────────────────────────────

    const PREVIEW: &str = r#"{"details":{"info_hash":"aa","name":"Show","output_folder":"","total_pieces":4,
        "files":[{"name":"a.mkv","components":["Show","a.mkv"],"length":700,"included":true},
                 {"name":"b.nfo","components":["Show","b.nfo"],"length":10,"included":true}]},
        "output_folder":""}"#;

    #[gpui::test]
    fn a_magnet_lists_its_files_without_being_added(cx: &mut TestAppContext) {
        let (runtime, server) = daemon(cx);
        runtime.block_on(async {
            Mock::given(method("POST"))
                .and(path("/torrents/resolve_magnet"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_raw(b"d4:infoe".to_vec(), "application/x-bittorrent"),
                )
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/torrents"))
                .and(wiremock::matchers::query_param("list_only", "true"))
                .respond_with(ResponseTemplate::new(200).set_body_raw(PREVIEW, "application/json"))
                .expect(1)
                .mount(&server)
                .await;
        });
        let status = cx.new(|_| StatusBar::new());
        let screen = cx.new(|cx| MainScreen::new(status.clone(), cx));
        screen.update(cx, |screen, cx| screen.open_add(cx));
        let dialog = screen.read_with(cx, |s, _| s.add.clone()).unwrap();
        dialog.update(cx, |dialog, cx| {
            dialog.fill_for_test(cx, HASH_MAGNET, "/data");
            dialog.request_preview(cx);
        });
        drive(cx, |cx| {
            dialog.read_with(cx, |d, _| {
                matches!(
                    d.preview_for_test(),
                    crate::screens::add_dialog::Preview::Ready(_)
                )
            })
        });
        dialog.read_with(cx, |d, _| match d.preview_for_test() {
            crate::screens::add_dialog::Preview::Ready(t) => {
                assert_eq!(t.files.as_ref().map(Vec::len), Some(2));
            }
            other => panic!("expected a preview, got {other:?}"),
        });
        runtime.block_on(server.verify());
        let added = runtime
            .block_on(server.received_requests())
            .unwrap()
            .into_iter()
            .any(|r| {
                r.url.path() == "/torrents" && !r.url.query().unwrap_or("").contains("list_only")
            });
        assert!(!added, "a preview must not add the torrent");
    }

    #[gpui::test]
    fn order_and_layout_options_ride_on_the_add(cx: &mut TestAppContext) {
        let (runtime, server) = daemon(cx);
        cx.update(ToastStack::init);
        runtime.block_on(async {
            Mock::given(method("POST"))
                .and(path("/torrents"))
                .and(wiremock::matchers::query_param("sequential_download", "true"))
                .and(wiremock::matchers::query_param("first_last_piece_priority", "true"))
                .and(wiremock::matchers::query_param("content_layout", "NoSubfolder"))
                .respond_with(ResponseTemplate::new(200).set_body_raw(
                    r#"{"id":9,"details":{"info_hash":"aa","output_folder":"/data"},"output_folder":"/data"}"#,
                    "application/json",
                ))
                .expect(1)
                .mount(&server)
                .await;
        });
        let status = cx.new(|_| StatusBar::new());
        let screen = cx.new(|cx| MainScreen::new(status.clone(), cx));
        screen.update(cx, |screen, cx| screen.open_add(cx));
        let dialog = screen.read_with(cx, |s, _| s.add.clone()).unwrap();
        dialog.update(cx, |dialog, cx| {
            dialog.fill_for_test(cx, HASH_MAGNET, "/data");
            dialog.set_order_for_test(true, true, rtbit_client::ContentLayout::NoSubfolder);
            dialog.submit(cx);
        });
        drive(cx, |cx| screen.read_with(cx, |s, _| s.add.is_none()));
        runtime.block_on(server.verify());
    }

    #[gpui::test]
    fn an_excluded_file_is_left_out_of_the_add(cx: &mut TestAppContext) {
        let (runtime, server) = daemon(cx);
        cx.update(ToastStack::init);
        runtime.block_on(async {
            Mock::given(method("POST"))
                .and(path("/torrents"))
                .and(wiremock::matchers::query_param("list_only", "true"))
                .respond_with(ResponseTemplate::new(200).set_body_raw(PREVIEW, "application/json"))
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/torrents"))
                .and(wiremock::matchers::query_param("only_files", "0"))
                .and(wiremock::matchers::query_param_is_missing("list_only"))
                .respond_with(ResponseTemplate::new(200).set_body_raw(
                    r#"{"id":9,"details":{"info_hash":"aa","output_folder":"/data"},"output_folder":"/data"}"#,
                    "application/json",
                ))
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/torrents/bulk/tags/add"))
                .and(wiremock::matchers::body_json(
                    serde_json::json!({"ids": [9], "tags": ["hd"]}),
                ))
                .respond_with(ResponseTemplate::new(200).set_body_raw("{}", "application/json"))
                .expect(1)
                .mount(&server)
                .await;
        });
        let status = cx.new(|_| StatusBar::new());
        let screen = cx.new(|cx| MainScreen::new(status.clone(), cx));
        screen.update(cx, |screen, cx| screen.open_add(cx));
        let dialog = screen.read_with(cx, |s, _| s.add.clone()).unwrap();
        dialog.update(cx, |dialog, cx| {
            dialog.set_file_for_test("show.torrent", b"d4:infoe");
            dialog.fill_for_test(cx, "", "/data");
            dialog.request_preview(cx);
        });
        drive(cx, |cx| {
            dialog.read_with(cx, |d, _| {
                matches!(
                    d.preview_for_test(),
                    crate::screens::add_dialog::Preview::Ready(_)
                )
            })
        });
        dialog.update(cx, |dialog, cx| {
            dialog.toggle_file(1, cx);
            dialog.fill_options_for_test(cx, "hd", "", ("", ""), ("", ""), false);
            dialog.submit(cx);
        });
        drive(cx, |cx| screen.read_with(cx, |s, _| s.add.is_none()));
        runtime.block_on(server.verify());
    }
}
