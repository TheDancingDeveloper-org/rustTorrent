//! Add-torrent dialog: a magnet link or a `.torrent` file, a save path, an
//! optional category, a start-paused switch and the per-torrent options: the
//! file selection (from a metadata preview), tags, a new name, speed and share
//! limits and "add to top of queue".
//!
//! The file tree comes from a preview the owner fetches when asked
//! ([`AddDialogEvent::Preview`]): a `.torrent` is read with `list_only`, a magnet
//! is resolved first with `/torrents/resolve_magnet`, so nothing is added.
//!
//! The dialog checks its input with the same rules the add-torrent flow applies, then
//! emits an [`AddDialogEvent::Submit`] carrying an [`AddRequest`]. The owner
//! (the main screen) sends the request through the bridge. The dialog never
//! talks to the daemon itself, so a cancel can never reach it.

use fluent_core::ThemeProvider as _;
use fluent_layout::{MessageBar, MessageIntent};
use fluent_primitives::{Button, ButtonAppearance, Checkbox, Label, LabelSize, Switch, TextInput};
use gpui::{
    AsyncApp, Context, Entity, EventEmitter, Focusable as _, IntoElement, KeyDownEvent,
    PathPromptOptions, Render, Task, WeakEntity, Window, div, prelude::*,
};
use rtbit_client::ContentLayout;
use rtbit_client::{Category, Torrent};
use rtbit_ui_core::{AddOptions, AddRequest, AddSource, format};

use crate::widgets::modal;

/// What the dialog tells its owner.
#[derive(Clone, Debug, PartialEq)]
pub enum AddDialogEvent {
    /// The input passed the checks. The owner sends the request and closes the dialog.
    Submit(Vec<AddRequest>),
    /// Fetch the metadata of this source without adding it, then call
    /// [`AddDialog::set_preview`].
    Preview(AddSource),
    /// The user cancelled. Nothing is sent.
    Cancel,
}

/// The add-torrent form. Owned by the main screen while it is open.
pub struct AddDialog {
    magnet: Entity<TextInput>,
    pub(crate) save_path: Entity<TextInput>,
    pub(crate) category: Entity<TextInput>,
    pub(crate) categories: Vec<Category>,
    pub(crate) category_save_path_hint: Option<String>,
    start_paused: bool,
    /// Name and bytes of the `.torrent` file the user picked.
    files: Vec<(String, Vec<u8>)>,
    error: Option<String>,
    /// Set once a request has been emitted, so a second submit sends nothing.
    submitted: bool,
    autofocused: bool,
    tags: Entity<TextInput>,
    /// The daemon's tag registry, offered as chips.
    pub(crate) known_tags: Vec<String>,
    rename: Entity<TextInput>,
    download_limit: Entity<TextInput>,
    upload_limit: Entity<TextInput>,
    ratio_limit: Entity<TextInput>,
    seed_minutes: Entity<TextInput>,
    top_of_queue: bool,
    sequential_download: bool,
    first_last_piece_priority: bool,
    content_layout: ContentLayout,
    preview: Preview,
    /// The source the preview was read from; a different source drops the selection.
    previewed: Option<AddSource>,
    /// One entry per previewed file: whether it is downloaded.
    included: Vec<bool>,
    _pick: Option<Task<()>>,
}

/// The metadata preview behind the file tree.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum Preview {
    #[default]
    None,
    Loading,
    Ready(Box<Torrent>),
    Failed(String),
}

impl EventEmitter<AddDialogEvent> for AddDialog {}

impl AddDialog {
    #[must_use]
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self::with_categories(Vec::new(), cx)
    }

    #[must_use]
    pub fn with_categories(categories: Vec<Category>, cx: &mut Context<Self>) -> Self {
        Self {
            magnet: cx.new(|_| TextInput::new().placeholder("magnet:?xt=urn:btih:")),
            save_path: cx.new(|_| TextInput::new().placeholder("Save path")),
            category: cx.new(|_| TextInput::new().placeholder("Category (optional)")),
            categories,
            category_save_path_hint: None,
            start_paused: false,
            files: Vec::new(),
            error: None,
            submitted: false,
            autofocused: false,
            tags: cx.new(|_| TextInput::new().placeholder("Tags, comma separated")),
            known_tags: Vec::new(),
            rename: cx.new(|_| TextInput::new().placeholder("Keep the torrent's name")),
            download_limit: cx.new(|_| TextInput::new().placeholder("Unlimited")),
            upload_limit: cx.new(|_| TextInput::new().placeholder("Unlimited")),
            ratio_limit: cx.new(|_| TextInput::new().placeholder("Global")),
            seed_minutes: cx.new(|_| TextInput::new().placeholder("Global")),
            top_of_queue: false,
            sequential_download: false,
            first_last_piece_priority: false,
            content_layout: ContentLayout::Original,
            preview: Preview::None,
            previewed: None,
            included: Vec::new(),
            _pick: None,
        }
    }

    /// The source a preview would read: the magnet, else the only chosen file.
    fn preview_source(&self, cx: &gpui::App) -> Option<AddSource> {
        let magnet = self.magnet.read(cx).text().trim().to_owned();
        if !magnet.is_empty() {
            return check_magnet(&magnet)
                .is_none()
                .then_some(AddSource::Magnet(magnet));
        }
        match self.files.as_slice() {
            [(name, bytes)] if !bytes.is_empty() => Some(AddSource::File {
                name: name.clone(),
                bytes: bytes.clone(),
            }),
            _ => None,
        }
    }

    /// Ask the owner to fetch the file list for the current source.
    pub(crate) fn request_preview(&mut self, cx: &mut Context<Self>) {
        let Some(source) = self.preview_source(cx) else {
            self.error = Some(
                "enter a valid magnet link or choose one .torrent file to list its files"
                    .to_owned(),
            );
            cx.notify();
            return;
        };
        self.preview = Preview::Loading;
        self.previewed = Some(source.clone());
        self.included.clear();
        self.error = None;
        cx.emit(AddDialogEvent::Preview(source));
        cx.notify();
    }

    /// The owner's answer to [`AddDialogEvent::Preview`]. Every file starts included.
    pub(crate) fn set_preview(&mut self, result: Result<Torrent, String>, cx: &mut Context<Self>) {
        match result {
            Ok(torrent) => {
                self.included = vec![true; torrent.files.as_ref().map_or(0, Vec::len)];
                self.preview = Preview::Ready(Box::new(torrent));
            }
            Err(message) => {
                self.included.clear();
                self.preview = Preview::Failed(message);
            }
        }
        cx.notify();
    }

    /// Drop a preview that no longer matches the source.
    fn clear_preview(&mut self) {
        self.preview = Preview::None;
        self.previewed = None;
        self.included.clear();
    }

    pub(crate) fn set_known_tags(&mut self, tags: Vec<String>, cx: &mut Context<Self>) {
        self.known_tags = tags;
        cx.notify();
    }

    /// Add a registry tag to the tag field, or take it out if it is already there.
    pub(crate) fn toggle_tag(&mut self, tag: &str, cx: &mut Context<Self>) {
        let mut tags = split_tags(self.tags.read(cx).text());
        if let Some(at) = tags.iter().position(|t| t == tag) {
            tags.remove(at);
        } else {
            tags.push(tag.to_owned());
        }
        let text = tags.join(", ");
        self.tags.update(cx, |field, cx| field.set_value(text, cx));
        cx.notify();
    }

    pub(crate) fn toggle_file(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(flag) = self.included.get_mut(index) {
            *flag = !*flag;
            cx.notify();
        }
    }

    fn set_all_files(&mut self, included: bool, cx: &mut Context<Self>) {
        self.included.iter_mut().for_each(|flag| *flag = included);
        cx.notify();
    }

    /// Read the option fields. `torrents` is how many torrents the options apply to.
    fn options(&self, torrents: usize, cx: &gpui::App) -> Result<AddOptions, String> {
        let only_files = match &self.preview {
            Preview::Ready(_) if torrents == 1 => {
                let picked = only_files(&self.included)?;
                if picked.is_some() && self.previewed != self.preview_source(cx) {
                    return Err("the source changed: list its files again".to_owned());
                }
                picked
            }
            _ => None,
        };
        let rename = self.rename.read(cx).text().trim().to_owned();
        if !rename.is_empty() && torrents > 1 {
            return Err("a new name applies to one torrent only".to_owned());
        }
        Ok(AddOptions {
            only_files,
            tags: split_tags(self.tags.read(cx).text()),
            rename,
            download_limit_bps: parse_kib(self.download_limit.read(cx).text(), "download limit")?,
            upload_limit_bps: parse_kib(self.upload_limit.read(cx).text(), "upload limit")?,
            ratio_limit: parse_ratio(self.ratio_limit.read(cx).text())?,
            seed_time_limit_secs: parse_minutes(self.seed_minutes.read(cx).text())?,
            top_of_queue: self.top_of_queue,
            sequential_download: self.sequential_download,
            first_last_piece_priority: self.first_last_piece_priority,
            content_layout: self.content_layout,
        })
    }

    /// The message shown when the input was refused, if any.
    #[must_use]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub(crate) fn select_category(&mut self, name: &str, cx: &mut Context<Self>) {
        self.category
            .update(cx, |field, cx| field.set_value(name, cx));
        self.category_save_path_hint = self
            .categories
            .iter()
            .find(|c| c.name == name)
            .and_then(|c| c.save_path.clone());
        if let Some(hint) = &self.category_save_path_hint {
            let current = self.save_path.read(cx).text().to_owned();
            if current.trim().is_empty() {
                self.save_path
                    .update(cx, |field, cx| field.set_value(hint.clone(), cx));
            }
        }
        cx.notify();
    }

    /// Check the input and emit a request, or show why it was refused.
    pub(crate) fn submit(&mut self, cx: &mut Context<Self>) {
        if self.submitted {
            return;
        }
        let magnet = self.magnet.read(cx).text().to_owned();
        let save_path = self.save_path.read(cx).text().to_owned();
        let category = self.category.read(cx).text().to_owned();
        let files = if magnet.trim().is_empty() {
            self.files
                .iter()
                .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
                .collect::<Vec<_>>()
        } else {
            vec![]
        };
        let requests = if magnet.trim().is_empty() {
            files
                .into_iter()
                .map(|file| validate_add("", Some(file), &save_path, &category, self.start_paused))
                .collect::<Result<Vec<_>, _>>()
        } else {
            validate_add(&magnet, None, &save_path, &category, self.start_paused)
                .map(|request| vec![request])
        };
        let requests = requests.and_then(|mut requests| {
            let options = self.options(requests.len(), cx)?;
            for request in &mut requests {
                request.options = options.clone();
            }
            Ok(requests)
        });
        match requests {
            Ok(requests) if !requests.is_empty() => {
                self.submitted = true;
                self.error = None;
                cx.emit(AddDialogEvent::Submit(requests));
            }
            Err(message) => {
                self.error = Some(message);
                cx.notify();
            }
            Ok(_) => {
                self.error = Some("enter a magnet link or choose a .torrent file".to_owned());
                cx.notify();
            }
        }
    }

    /// Ask the owner to close the dialog without sending anything.
    pub(crate) fn cancel(&mut self, cx: &mut Context<Self>) {
        cx.emit(AddDialogEvent::Cancel);
    }

    /// The daemon refused the request: show why and allow a retry.
    pub(crate) fn refused(&mut self, message: String, cx: &mut Context<Self>) {
        self.submitted = false;
        self.error = Some(message);
        cx.notify();
    }

    pub(crate) fn set_file(&mut self, name: String, bytes: Vec<u8>, cx: &mut Context<Self>) {
        self.files = vec![(name, bytes)];
        self.clear_preview();
        self.error = None;
        cx.notify();
    }

    pub(crate) fn set_files(&mut self, files: Vec<(String, Vec<u8>)>, cx: &mut Context<Self>) {
        self.files = files;
        self.clear_preview();
        self.error = None;
        cx.notify();
    }

    pub(crate) fn set_error(&mut self, message: String, cx: &mut Context<Self>) {
        self.error = Some(message);
        cx.notify();
    }

    /// Open the native file picker for one `.torrent` file and read it off the UI thread.
    fn pick_file(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            starting_directory: None,
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        self._pick = Some(
            cx.spawn(async move |view: WeakEntity<Self>, cx: &mut AsyncApp| {
                let Ok(Ok(Some(paths))) = picked.await else {
                    return;
                };
                let Some(path) = paths.into_iter().next() else {
                    return;
                };
                let name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("torrent")
                    .to_owned();
                let read = cx
                    .background_executor()
                    .spawn(async move { std::fs::read(&path) })
                    .await;
                let _ = view.update(cx, |dialog, cx| {
                    match read {
                        Ok(bytes) => {
                            dialog.set_file(name, bytes, cx);
                        }
                        Err(err) => dialog.error = Some(format!("could not read {name}: {err}")),
                    }
                    cx.notify();
                });
            }),
        );
    }

    /// Ask the system for a folder and put it in the save-path field.
    fn pick_folder(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            starting_directory: None,
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        self._pick = Some(
            cx.spawn(async move |view: WeakEntity<Self>, cx: &mut AsyncApp| {
                let Ok(Ok(Some(paths))) = picked.await else {
                    return;
                };
                let Some(path) = paths.into_iter().next() else {
                    return;
                };
                let _ = view.update(cx, |dialog, cx| {
                    dialog
                        .save_path
                        .update(cx, |input, cx| input.set_value(path.to_string_lossy(), cx));
                    cx.notify();
                });
            }),
        );
    }

    /// Fill the magnet field, for a magnet taken from the clipboard.
    pub(crate) fn prefill_magnet(&self, magnet: &str, cx: &mut Context<Self>) {
        self.magnet
            .update(cx, |field, cx| field.set_value(magnet.to_owned(), cx));
    }

    /// The text in the magnet field.
    #[cfg(test)]
    pub(crate) fn magnet_text(&self, cx: &gpui::App) -> String {
        self.magnet.read(cx).text().to_owned()
    }

    #[cfg(test)]
    pub(crate) fn magnet_focus(&self, cx: &gpui::App) -> gpui::FocusHandle {
        self.magnet.focus_handle(cx)
    }

    /// Stand in for the native picker: set the chosen `.torrent` file, for tests.
    #[cfg(test)]
    pub(crate) fn set_file_for_test(&mut self, name: &str, bytes: &[u8]) {
        self.files = vec![(name.to_owned(), bytes.to_vec())];
    }

    #[cfg(test)]
    pub(crate) fn preview_for_test(&self) -> &Preview {
        &self.preview
    }

    /// Fill the option fields, for tests.
    #[cfg(test)]
    pub(crate) fn fill_options_for_test(
        &mut self,
        cx: &mut gpui::App,
        tags: &str,
        rename: &str,
        limits: (&str, &str),
        share: (&str, &str),
        top_of_queue: bool,
    ) {
        for (field, value) in [
            (&self.tags, tags),
            (&self.rename, rename),
            (&self.download_limit, limits.0),
            (&self.upload_limit, limits.1),
            (&self.ratio_limit, share.0),
            (&self.seed_minutes, share.1),
        ] {
            field.update(cx, |field, cx| field.set_value(value, cx));
        }
        self.top_of_queue = top_of_queue;
    }

    /// Set the download-order and layout options, for tests.
    #[cfg(test)]
    pub(crate) fn set_order_for_test(
        &mut self,
        sequential: bool,
        first_last: bool,
        layout: ContentLayout,
    ) {
        self.sequential_download = sequential;
        self.first_last_piece_priority = first_last;
        self.content_layout = layout;
    }

    /// Type a magnet and a save path, for tests outside this module.
    #[cfg(test)]
    pub(crate) fn fill_for_test(&self, cx: &mut gpui::App, magnet: &str, save_path: &str) {
        self.magnet
            .update(cx, |field, cx| field.set_value(magnet, cx));
        self.save_path
            .update(cx, |field, cx| field.set_value(save_path, cx));
    }
}

impl AddDialog {
    /// The file tree with include boxes, after a preview; a "List files" button before.
    fn render_files(
        &self,
        colors: &fluent_core::ColorScheme,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let muted = crate::widgets::sidebar::muted(colors);
        let list_me = cx.entity();
        let mut section = div().flex().flex_col().gap_1().child(
            div()
                .flex()
                .flex_row()
                .gap_2()
                .items_center()
                .child(Label::new("Files"))
                .child(
                    Button::new("add-list-files")
                        .label("List files")
                        .icon("icons/document.svg")
                        .on_click(move |_, _, app| {
                            list_me.update(app, |dialog, cx| dialog.request_preview(cx));
                        }),
                ),
        );
        match &self.preview {
            Preview::None => {
                section = section.child(
                    Label::new("All files are downloaded. List files to choose which.")
                        .size(LabelSize::Caption)
                        .color(muted),
                );
            }
            Preview::Loading => {
                section = section.child(
                    Label::new("Reading metadata\u{2026} a magnet waits for peers.")
                        .size(LabelSize::Caption)
                        .color(muted),
                );
            }
            Preview::Failed(message) => {
                section = section.child(
                    MessageBar::new(format!("Could not list files: {message}"))
                        .intent(MessageIntent::Warning),
                );
            }
            Preview::Ready(torrent) => {
                let files = torrent.files.as_deref().unwrap_or_default();
                let total: u64 = files.iter().map(|f| f.length).sum();
                let wanted: u64 = files
                    .iter()
                    .zip(&self.included)
                    .filter(|(_, on)| **on)
                    .map(|(f, _)| f.length)
                    .sum();
                section = section.child(
                    Label::new(info_line(torrent, total, wanted))
                        .size(LabelSize::Caption)
                        .color(muted),
                );
                let all_me = cx.entity();
                let none_me = cx.entity();
                section = section.child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .child(Button::new("add-files-all").label("Select all").on_click(
                            move |_, _, app| {
                                all_me.update(app, |dialog, cx| dialog.set_all_files(true, cx));
                            },
                        ))
                        .child(Button::new("add-files-none").label("Select none").on_click(
                            move |_, _, app| {
                                none_me.update(app, |dialog, cx| dialog.set_all_files(false, cx));
                            },
                        )),
                );
                let mut list = div()
                    .id("add-file-list")
                    .flex()
                    .flex_col()
                    .gap_1()
                    .max_h(gpui::px(180.0))
                    .overflow_y_scroll();
                for (index, file) in files.iter().enumerate() {
                    let me = cx.entity();
                    let on = self.included.get(index).copied().unwrap_or(true);
                    let path = if file.components.is_empty() {
                        file.name.clone()
                    } else {
                        file.components.join("/")
                    };
                    list = list.child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .items_center()
                            .child(Checkbox::new(("add-file", index)).checked(on).on_click(
                                move |_, _, _, app| {
                                    me.update(app, |dialog, cx| dialog.toggle_file(index, cx));
                                },
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .child(Label::new(path).truncate()),
                            )
                            .child(
                                Label::new(format::bytes(file.length))
                                    .size(LabelSize::Caption)
                                    .color(muted),
                            ),
                    );
                }
                section = section.child(list);
            }
        }
        section.into_any_element()
    }

    /// Tags, rename, limits and queue placement.
    fn render_options(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors.clone();
        let muted = crate::widgets::sidebar::muted(&colors);
        let mut tags = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(Label::new("Tags"))
            .child(self.tags.clone());
        if !self.known_tags.is_empty() {
            let chosen = split_tags(self.tags.read(cx).text());
            let mut chips = div().flex().flex_row().flex_wrap().gap_1();
            for (i, tag) in self.known_tags.iter().enumerate() {
                let me = cx.entity();
                let name = tag.clone();
                let bg = if chosen.contains(tag) {
                    colors.accent.opacity(0.25)
                } else {
                    colors.subtle_selected
                };
                chips = chips.child(
                    div()
                        .id(gpui::ElementId::Name(format!("tag-chip-{i}").into()))
                        .px_2()
                        .py(gpui::px(2.0))
                        .rounded(gpui::px(cx.theme().radii.md))
                        .bg(bg)
                        .cursor_pointer()
                        .hover(move |style| style.bg(colors.subtle_hover))
                        .on_click(move |_, _, app| {
                            let name = name.clone();
                            me.update(app, |dialog, cx| dialog.toggle_tag(&name, cx));
                        })
                        .child(
                            Label::new(tag.clone())
                                .size(LabelSize::Caption)
                                .color(muted),
                        ),
                );
            }
            tags = tags.child(chips);
        }
        let pair =
            |a: &'static str, ea: Entity<TextInput>, b: &'static str, eb: Entity<TextInput>| {
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(div().flex_1().child(field(a, ea)))
                    .child(div().flex_1().child(field(b, eb)))
            };
        let queue_me = cx.entity();
        let seq_me = cx.entity();
        let fl_me = cx.entity();
        let mut layouts = div().flex().flex_row().gap_1();
        for (i, (layout, label)) in [
            (ContentLayout::Original, "Original"),
            (ContentLayout::Subfolder, "Create subfolder"),
            (ContentLayout::NoSubfolder, "Don't create subfolder"),
        ]
        .into_iter()
        .enumerate()
        {
            let me = cx.entity();
            let appearance = if self.content_layout == layout {
                ButtonAppearance::Accent
            } else {
                ButtonAppearance::Subtle
            };
            layouts = layouts.child(
                Button::new(("add-layout", i))
                    .label(label)
                    .appearance(appearance)
                    .on_click(move |_, _, app| {
                        me.update(app, |dialog, cx| {
                            dialog.content_layout = layout;
                            cx.notify();
                        });
                    }),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(tags)
            .child(field("Rename", self.rename.clone()))
            .child(pair(
                "Download limit (KiB/s)",
                self.download_limit.clone(),
                "Upload limit (KiB/s)",
                self.upload_limit.clone(),
            ))
            .child(pair(
                "Share ratio limit",
                self.ratio_limit.clone(),
                "Seeding time limit (min)",
                self.seed_minutes.clone(),
            ))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Switch::new("add-top-of-queue")
                            .on(self.top_of_queue)
                            .on_click(move |next, _, _, app| {
                                queue_me.update(app, |dialog, cx| {
                                    dialog.top_of_queue = next;
                                    cx.notify();
                                });
                            }),
                    )
                    .child(Label::new("Add to top of queue")),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(Label::new("Content layout"))
                    .child(layouts),
            )
            .child(switch(
                "add-sequential",
                self.sequential_download,
                "Download in sequential order",
                move |next, app| {
                    seq_me.update(app, |dialog, cx| {
                        dialog.sequential_download = next;
                        cx.notify();
                    });
                },
            ))
            .child(switch(
                "add-first-last",
                self.first_last_piece_priority,
                "Download first and last pieces first",
                move |next, app| {
                    fl_me.update(app, |dialog, cx| {
                        dialog.first_last_piece_priority = next;
                        cx.notify();
                    });
                },
            ))
    }
}

/// Name, size, file count and piece size of a previewed torrent.
fn info_line(torrent: &Torrent, total: u64, wanted: u64) -> String {
    let name = torrent.name.as_deref().unwrap_or("(unnamed)");
    let count = torrent.files.as_ref().map_or(0, Vec::len);
    let mut line = format!(
        "{name} \u{2022} {} of {} selected \u{2022} {count} file{}",
        format::bytes(wanted),
        format::bytes(total),
        if count == 1 { "" } else { "s" },
    );
    if let Some(piece) = piece_size(total, torrent.total_pieces) {
        line.push_str(&format!(
            " \u{2022} {} pieces of {}",
            torrent.total_pieces,
            format::bytes(piece)
        ));
    }
    line
}

/// The piece length implied by the total size and piece count: every piece but
/// the last is full, and piece lengths are powers of two.
pub fn piece_size(total: u64, pieces: u32) -> Option<u64> {
    if pieces == 0 || total == 0 {
        return None;
    }
    Some(total.div_ceil(u64::from(pieces)).next_power_of_two())
}

/// A switch with its label to the right.
fn switch(
    id: &'static str,
    on: bool,
    label: &'static str,
    toggle: impl Fn(bool, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .flex()
        .gap_2()
        .items_center()
        .child(
            Switch::new(id)
                .on(on)
                .on_click(move |next, _, _, app| toggle(next, app)),
        )
        .child(Label::new(label))
}

fn field(label: &'static str, input: Entity<TextInput>) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(Label::new(label))
        .child(input)
}

impl Render for AddDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.autofocused {
            self.autofocused = true;
            // The input only owns its focus handle once it has rendered, so focus it after
            // this frame has drawn.
            cx.defer_in(window, |dialog, window, cx| {
                let focus = dialog.magnet.focus_handle(cx);
                window.focus(&focus, cx);
            });
        }
        let colors = cx.theme().colors.clone();
        let file_label = self
            .files
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let file_label = if file_label.is_empty() {
            "No file chosen".to_owned()
        } else {
            file_label
        };
        let pick_me = cx.entity();
        let folder_me = cx.entity();
        let paused_me = cx.entity();
        let cancel_me = cx.entity();
        let add_me = cx.entity();
        let muted = crate::widgets::sidebar::muted(&colors);

        let mut card = modal::card(
            "Add torrent",
            Some("Paste a magnet link or choose a .torrent file.".to_owned()),
            520.0,
            cx,
        )
        .child(field("Magnet link", self.magnet.clone()))
        .child(
            div()
                .flex()
                .gap_2()
                .items_center()
                .child(
                    Button::new("add-pick-file")
                        .label("Choose .torrent\u{2026}")
                        .icon("icons/document.svg")
                        .on_click(move |_, _, app| {
                            pick_me.update(app, |dialog, cx| dialog.pick_file(cx));
                        }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .child(Label::new(file_label).color(muted).truncate()),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(Label::new("Save path"))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .items_center()
                        .child(div().flex_1().min_w_0().child(self.save_path.clone()))
                        .child(
                            Button::new("add-pick-folder")
                                .label("Choose folder\u{2026}")
                                .icon("icons/folder.svg")
                                .on_click(move |_, _, app| {
                                    folder_me.update(app, |dialog, cx| dialog.pick_folder(cx));
                                }),
                        ),
                ),
        );
        // Category field with suggestion chips when daemon categories are available.
        if self.categories.is_empty() {
            card = card.child(field("Category", self.category.clone()));
        } else {
            let mut cat_section = div().flex().flex_col().gap_1();
            cat_section = cat_section.child(Label::new("Category"));
            cat_section = cat_section.child(self.category.clone());
            let mut chips = div().flex().flex_row().flex_wrap().gap_1();
            for (i, cat) in self.categories.iter().enumerate() {
                let name = cat.name.clone();
                let chip_me = cx.entity();
                chips = chips.child(
                    div()
                        .id(gpui::ElementId::Name(format!("cat-chip-{i}").into()))
                        .px_2()
                        .py(gpui::px(2.0))
                        .rounded(gpui::px(cx.theme().radii.md))
                        .bg(colors.subtle_selected)
                        .cursor_pointer()
                        .hover(move |style| style.bg(colors.subtle_hover))
                        .on_click(move |_, _, app| {
                            let name = name.clone();
                            chip_me.update(app, |dialog, cx| dialog.select_category(&name, cx));
                        })
                        .child(
                            Label::new(cat.name.clone())
                                .size(LabelSize::Caption)
                                .color(muted),
                        ),
                );
            }
            cat_section = cat_section.child(chips);
            if let Some(hint) = &self.category_save_path_hint {
                cat_section = cat_section.child(
                    Label::new(format!("Category save path: {hint}"))
                        .size(LabelSize::Caption)
                        .color(muted),
                );
            }
            card = card.child(cat_section);
        }
        card = card.child(
            div()
                .flex()
                .gap_2()
                .items_center()
                .child(
                    Switch::new("add-start-paused")
                        .on(self.start_paused)
                        .on_click(move |next, _, _, app| {
                            paused_me.update(app, |dialog, cx| {
                                dialog.start_paused = next;
                                cx.notify();
                            });
                        }),
                )
                .child(Label::new("Start paused")),
        );
        card = card.child(self.render_files(&colors, cx));
        card = card.child(self.render_options(cx));
        if let Some(message) = &self.error {
            card = card.child(MessageBar::new(message.clone()).intent(MessageIntent::Error));
        }
        card = card.child(
            modal::actions()
                .child(
                    Button::new("add-cancel")
                        .label("Cancel")
                        .on_click(move |_, _, app| {
                            cancel_me.update(app, |dialog, cx| dialog.cancel(cx));
                        }),
                )
                .child(
                    Button::new("add-submit")
                        .label("Add torrent")
                        .appearance(ButtonAppearance::Accent)
                        .on_click(move |_, _, app| {
                            add_me.update(app, |dialog, cx| dialog.submit(cx));
                        }),
                ),
        );

        let keys = div().id("add-dialog").capture_key_down(cx.listener(
            |dialog, event: &KeyDownEvent, _, cx| match event.keystroke.key.as_str() {
                "escape" => {
                    dialog.cancel(cx);
                    cx.stop_propagation();
                }
                "enter" => {
                    dialog.submit(cx);
                    cx.stop_propagation();
                }
                _ => {}
            },
        ));
        modal::overlay(keys, card, window)
    }
}

/// Client-side checks, the same rules the add-torrent flow applies. The daemon
/// still rejects a bad magnet or a bad path. A magnet wins over a file.
pub fn validate_add(
    magnet: &str,
    file: Option<(&str, &[u8])>,
    save_path: &str,
    category: &str,
    start_paused: bool,
) -> Result<AddRequest, String> {
    let save_path = save_path.trim().to_owned();
    if let Some(message) = check_save_path(&save_path) {
        return Err(message.to_owned());
    }
    let magnet = magnet.trim();
    let source = if !magnet.is_empty() {
        if let Some(message) = check_magnet(magnet) {
            return Err(message.to_owned());
        }
        AddSource::Magnet(magnet.to_owned())
    } else if let Some((name, bytes)) = file.filter(|(_, bytes)| !bytes.is_empty()) {
        AddSource::File {
            name: name.to_owned(),
            bytes: bytes.to_vec(),
        }
    } else {
        return Err("enter a magnet link or choose a .torrent file".to_owned());
    };
    Ok(AddRequest {
        source,
        save_path,
        category: category.trim().to_owned(),
        start_paused,
        options: AddOptions::default(),
    })
}

/// Tags from a comma-separated field: trimmed, blanks dropped, duplicates removed.
pub fn split_tags(text: &str) -> Vec<String> {
    let mut tags: Vec<String> = Vec::new();
    for tag in text.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        if !tags.iter().any(|t| t == tag) {
            tags.push(tag.to_owned());
        }
    }
    tags
}

/// The `only_files` list for a file selection: `None` when every file is in,
/// refused when none is.
pub fn only_files(included: &[bool]) -> Result<Option<Vec<usize>>, String> {
    if included.iter().all(|flag| *flag) {
        return Ok(None);
    }
    let picked: Vec<usize> = included
        .iter()
        .enumerate()
        .filter_map(|(index, flag)| flag.then_some(index))
        .collect();
    if picked.is_empty() {
        return Err("select at least one file to download".to_owned());
    }
    Ok(Some(picked))
}

/// A speed cap in KiB/s. Blank or 0 is unlimited.
pub fn parse_kib(text: &str, what: &str) -> Result<Option<u32>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let kib: u32 = text
        .parse()
        .map_err(|_| format!("{what} must be a whole number of KiB/s"))?;
    if kib == 0 {
        return Ok(None);
    }
    kib.checked_mul(1024)
        .map(Some)
        .ok_or_else(|| format!("{what} is too large"))
}

/// A share-ratio limit. Blank leaves the global limit in force.
pub fn parse_ratio(text: &str) -> Result<Option<f64>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    match text.parse::<f64>() {
        Ok(ratio) if ratio.is_finite() && ratio >= 0.0 => Ok(Some(ratio)),
        _ => Err("ratio limit must be a number of 0 or more".to_owned()),
    }
}

/// A seeding-time limit in minutes, returned in seconds. Blank leaves the global limit.
pub fn parse_minutes(text: &str) -> Result<Option<u64>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    text.parse::<u64>()
        .ok()
        .and_then(|minutes| minutes.checked_mul(60))
        .map(Some)
        .ok_or_else(|| "seeding time must be a whole number of minutes".to_owned())
}

fn check_magnet(magnet: &str) -> Option<&'static str> {
    let Some(rest) = magnet.strip_prefix("magnet:?") else {
        return Some("magnet link must start with magnet:?");
    };
    let ok = rest.split('&').any(|part| {
        let mut key_value = part.splitn(2, '=');
        key_value.next() == Some("xt")
            && key_value
                .next()
                .is_some_and(|value| value.to_ascii_lowercase().starts_with("urn:btih:"))
    });
    if ok {
        None
    } else {
        Some("magnet link needs xt=urn:btih:")
    }
}

fn check_save_path(path: &str) -> Option<&'static str> {
    if path.is_empty() {
        return Some("save path is required");
    }
    if path.contains('\0') {
        return Some("save path contains a null");
    }
    if path.contains('\n') || path.contains('\r') {
        return Some("save path must be a single line");
    }
    None
}

#[cfg(test)]
mod validation {
    use super::*;

    const HASH_MAGNET: &str =
        "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=Example";

    #[test]
    fn a_magnet_without_a_hash_is_refused() {
        let err = validate_add("magnet:?dn=nohash", None, "/data", "", false).unwrap_err();
        assert_eq!(err, "magnet link needs xt=urn:btih:");
    }

    #[test]
    fn a_link_that_is_not_a_magnet_is_refused() {
        let err = validate_add("https://example.com/x", None, "/data", "", false).unwrap_err();
        assert_eq!(err, "magnet link must start with magnet:?");
    }

    #[test]
    fn a_blank_path_is_refused() {
        let err = validate_add(HASH_MAGNET, None, "  ", "", false).unwrap_err();
        assert_eq!(err, "save path is required");
    }

    #[test]
    fn nothing_to_add_is_refused() {
        let err = validate_add("", None, "/data", "", false).unwrap_err();
        assert_eq!(err, "enter a magnet link or choose a .torrent file");
    }

    #[test]
    fn a_good_magnet_and_path_is_accepted() {
        let request =
            validate_add(HASH_MAGNET, None, " /data/incoming ", " movies ", true).expect("valid");
        assert!(matches!(request.source, AddSource::Magnet(_)));
        assert_eq!(request.save_path, "/data/incoming");
        assert_eq!(request.category, "movies");
        assert!(request.start_paused);
    }

    #[test]
    fn a_file_is_accepted_when_no_magnet_is_given() {
        let bytes = b"d4:infod4:name1:xee";
        let request =
            validate_add("", Some(("x.torrent", bytes)), "/data", "", false).expect("valid");
        match request.source {
            AddSource::File { name, bytes: sent } => {
                assert_eq!(name, "x.torrent");
                assert_eq!(sent, bytes);
            }
            other => panic!("expected a file source, got {other:?}"),
        }
    }

    #[test]
    fn a_magnet_wins_over_a_file() {
        let request = validate_add(HASH_MAGNET, Some(("x.torrent", b"d")), "/data", "", false)
            .expect("valid");
        assert!(matches!(request.source, AddSource::Magnet(_)));
    }

    #[test]
    fn tags_are_trimmed_and_deduplicated() {
        assert_eq!(split_tags(" a, b ,,a, c "), vec!["a", "b", "c"]);
        assert!(split_tags("  ").is_empty());
    }

    #[test]
    fn every_file_included_sends_no_selection() {
        assert_eq!(only_files(&[true, true]), Ok(None));
        assert_eq!(only_files(&[true, false, true]), Ok(Some(vec![0, 2])));
        assert_eq!(
            only_files(&[false, false]),
            Err("select at least one file to download".to_owned())
        );
    }

    #[test]
    fn limits_parse_to_bytes_and_seconds() {
        assert_eq!(parse_kib("", "x"), Ok(None));
        assert_eq!(parse_kib("0", "x"), Ok(None));
        assert_eq!(parse_kib(" 512 ", "x"), Ok(Some(512 * 1024)));
        assert!(parse_kib("fast", "x").is_err());
        assert!(parse_kib("9999999", "x").is_err());
        assert_eq!(parse_ratio("1.5"), Ok(Some(1.5)));
        assert!(parse_ratio("-1").is_err());
        assert_eq!(parse_minutes("90"), Ok(Some(5400)));
        assert!(parse_minutes("1.5").is_err());
    }

    #[test]
    fn piece_size_is_the_power_of_two_behind_the_count() {
        assert_eq!(piece_size(10 * 262_144 - 5, 10), Some(262_144));
        assert_eq!(piece_size(0, 0), None);
    }
}

/// `AddRequest::send` against a stand-in daemon: each option becomes the request
/// the detail pane and `torrents/info` read back.
#[cfg(test)]
mod round_trip {
    use rtbit_ui_core::{AddOptions, AddRequest, AddSource};
    use wiremock::matchers::{body_json, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const LOGIN: &str = include_str!("../../../rtbit-client/tests/fixtures/login.json");

    async fn ok(server: &MockServer, route: &str, body: serde_json::Value) {
        Mock::given(method("POST"))
            .and(path(route))
            .and(body_json(body))
            .respond_with(ResponseTemplate::new(200).set_body_raw("{}", "application/json"))
            .expect(1)
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn every_option_is_sent_with_or_after_the_add() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/auth/login"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(LOGIN, "application/json"))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/torrents"))
            .and(query_param("only_files", "1"))
            .and(query_param("paused", "true"))
            .and(query_param("category", "tv"))
            .and(query_param("sequential_download", "true"))
            .and(query_param("first_last_piece_priority", "true"))
            .and(query_param("content_layout", "Subfolder"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                r#"{"id":4,"details":{"info_hash":"aa","output_folder":"/d"},"output_folder":"/d"}"#,
                "application/json",
            ))
            .expect(1)
            .mount(&server)
            .await;
        ok(
            &server,
            "/torrents/bulk/tags/add",
            serde_json::json!({"ids": [4], "tags": ["a", "b"]}),
        )
        .await;
        ok(
            &server,
            "/torrents/4/rename",
            serde_json::json!({"name": "New"}),
        )
        .await;
        ok(
            &server,
            "/torrents/4/limits",
            serde_json::json!({"download_bps": 2048, "upload_bps": null}),
        )
        .await;
        ok(
            &server,
            "/torrents/4/seed_limits",
            serde_json::json!({"ratio_limit": 2.0, "time_limit_secs": 600}),
        )
        .await;
        Mock::given(method("POST"))
            .and(path("/torrents/4/queue/top"))
            .respond_with(ResponseTemplate::new(200).set_body_raw("{}", "application/json"))
            .expect(1)
            .mount(&server)
            .await;

        let mut client = rtbit_client::Client::new(server.uri()).unwrap();
        client.login("ada", "secret").await.unwrap();
        let request = AddRequest {
            source: AddSource::File {
                name: "x.torrent".into(),
                bytes: b"d4:infoe".to_vec(),
            },
            save_path: "/d".into(),
            category: "tv".into(),
            start_paused: true,
            options: AddOptions {
                only_files: Some(vec![1]),
                tags: vec!["a".into(), "b".into()],
                rename: "New".into(),
                download_limit_bps: Some(2048),
                upload_limit_bps: None,
                ratio_limit: Some(2.0),
                seed_time_limit_secs: Some(600),
                top_of_queue: true,
                sequential_download: true,
                first_last_piece_priority: true,
                content_layout: rtbit_client::ContentLayout::Subfolder,
            },
        };
        request.send(&mut client).await.unwrap();
        server.verify().await;
    }

    #[tokio::test]
    async fn a_plain_add_makes_one_request() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/auth/login"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(LOGIN, "application/json"))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/torrents"))
            .and(wiremock::matchers::query_param_is_missing("only_files"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                r#"{"id":4,"details":{"info_hash":"aa","output_folder":"/d"},"output_folder":"/d"}"#,
                "application/json",
            ))
            .expect(1)
            .mount(&server)
            .await;
        let mut client = rtbit_client::Client::new(server.uri()).unwrap();
        client.login("ada", "secret").await.unwrap();
        let request = AddRequest {
            source: AddSource::Magnet("magnet:?xt=urn:btih:00".into()),
            save_path: "/d".into(),
            category: String::new(),
            start_paused: false,
            options: AddOptions::default(),
        };
        request.send(&mut client).await.unwrap();
        server.verify().await;
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
    }
}
