//! Add-torrent dialog: a magnet link or a `.torrent` file, a save path, an
//! optional category and a start-paused switch.
//!
//! The dialog checks its input with the same rules the add-torrent flow applies, then
//! emits an [`AddDialogEvent::Submit`] carrying an [`AddRequest`]. The owner
//! (the main screen) sends the request through the bridge. The dialog never
//! talks to the daemon itself, so a cancel can never reach it.

use crate::widgets::toggle_switch::ToggleSwitch as Switch;
use fluent_core::ThemeProvider as _;
use fluent_layout::{MessageBar, MessageIntent};
use fluent_primitives::{Button, ButtonAppearance, Label, LabelSize, TextInput};
use gpui::{
    AsyncApp, Context, Entity, EventEmitter, Focusable as _, IntoElement, KeyDownEvent,
    PathPromptOptions, Render, Task, WeakEntity, Window, div, prelude::*,
};
use rtbit_client::Category;
use rtbit_ui_core::{AddRequest, AddSource};

use crate::widgets::modal;

/// What the dialog tells its owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AddDialogEvent {
    /// The input passed the checks. The owner sends the request and closes the dialog.
    Submit(Vec<AddRequest>),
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
    default_save_path: Option<String>,
    start_paused: bool,
    /// Name and bytes of the `.torrent` file the user picked.
    files: Vec<(String, Vec<u8>)>,
    error: Option<String>,
    /// Set once a request has been emitted, so a second submit sends nothing.
    submitted: bool,
    autofocused: bool,
    _pick: Option<Task<()>>,
}

impl EventEmitter<AddDialogEvent> for AddDialog {}

impl AddDialog {
    #[must_use]
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self::with_categories(Vec::new(), cx)
    }

    #[must_use]
    pub fn with_categories(categories: Vec<Category>, cx: &mut Context<Self>) -> Self {
        Self::with_defaults(categories, None, cx)
    }

    #[must_use]
    pub fn with_defaults(
        categories: Vec<Category>,
        default_save_path: Option<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial_path = default_save_path.clone();
        let save_path = cx.new(|cx| {
            let mut input = TextInput::new().placeholder("Save path");
            if let Some(path) = initial_path
                && !path.trim().is_empty()
            {
                input.set_value(path, cx);
            }
            input
        });
        Self {
            magnet: cx
                .new(|_| TextInput::new().placeholder("magnet:?xt=urn:btih:... (one or more)")),
            save_path,
            category: cx.new(|_| TextInput::new().placeholder("Category (optional)")),
            categories,
            category_save_path_hint: None,
            default_save_path,
            start_paused: false,
            files: Vec::new(),
            error: None,
            submitted: false,
            autofocused: false,
            _pick: None,
        }
    }

    /// Pre-fill the default save path if the user has not typed a custom one.
    pub fn set_default_save_path(&mut self, path: String, cx: &mut Context<Self>) {
        if path.trim().is_empty() {
            return;
        }
        let current = self.save_path.read(cx).text().to_owned();
        if current.trim().is_empty() || self.default_save_path.as_deref() == Some(current.trim()) {
            self.save_path
                .update(cx, |field, cx| field.set_value(path.clone(), cx));
        }
        self.default_save_path = Some(path);
        cx.notify();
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
            if current.trim().is_empty()
                || self.default_save_path.as_deref() == Some(current.trim())
            {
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
        let mut requests = Vec::new();
        if !magnet.trim().is_empty() {
            // Support bulk magnet links separated by newlines or whitespace.
            let entries: Vec<&str> = magnet
                .split_whitespace()
                .filter(|s| !s.is_empty())
                .collect();
            for entry in entries {
                match validate_add(entry, None, &save_path, &category, self.start_paused) {
                    Ok(req) => requests.push(req),
                    Err(message) => {
                        self.error = Some(message);
                        cx.notify();
                        return;
                    }
                }
            }
        }
        for (name, bytes) in &self.files {
            match validate_add(
                "",
                Some((name.as_str(), bytes.as_slice())),
                &save_path,
                &category,
                self.start_paused,
            ) {
                Ok(req) => requests.push(req),
                Err(message) => {
                    self.error = Some(message);
                    cx.notify();
                    return;
                }
            }
        }
        if !requests.is_empty() {
            self.submitted = true;
            self.error = None;
            cx.emit(AddDialogEvent::Submit(requests));
        } else {
            self.error = Some("enter a magnet link or choose a .torrent file".to_owned());
            cx.notify();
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

    pub(crate) fn set_files(&mut self, files: Vec<(String, Vec<u8>)>, cx: &mut Context<Self>) {
        self.files = files;
        self.error = None;
        cx.notify();
    }

    pub(crate) fn set_error(&mut self, message: String, cx: &mut Context<Self>) {
        self.error = Some(message);
        cx.notify();
    }

    /// Open the native file picker for one or more `.torrent` files and read them off the UI thread.
    fn pick_file(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        self._pick = Some(
            cx.spawn(async move |view: WeakEntity<Self>, cx: &mut AsyncApp| {
                let Ok(Ok(Some(paths))) = picked.await else {
                    return;
                };
                if paths.is_empty() {
                    return;
                }
                let read = cx
                    .background_executor()
                    .spawn(async move {
                        let mut loaded = Vec::with_capacity(paths.len());
                        for path in paths {
                            let name = path
                                .file_name()
                                .and_then(|name| name.to_str())
                                .unwrap_or("torrent")
                                .to_owned();
                            let bytes = std::fs::read(&path)
                                .map_err(|err| format!("could not read {name}: {err}"))?;
                            loaded.push((name, bytes));
                        }
                        Ok::<_, String>(loaded)
                    })
                    .await;
                let _ = view.update(cx, |dialog, cx| {
                    match read {
                        Ok(files) => {
                            dialog.set_files(files, cx);
                        }
                        Err(message) => dialog.error = Some(message),
                    }
                    cx.notify();
                });
            }),
        );
    }

    /// Ask the system for a folder and put it in the save-path field.
    fn pick_folder(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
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

    /// Type a magnet and a save path, for tests outside this module.
    #[cfg(test)]
    pub(crate) fn fill_for_test(&self, cx: &mut gpui::App, magnet: &str, save_path: &str) {
        self.magnet
            .update(cx, |field, cx| field.set_value(magnet, cx));
        self.save_path
            .update(cx, |field, cx| field.set_value(save_path, cx));
    }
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
    })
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
}
