//! Zed-style command palette: a floating overlay with a search box and a
//! filtered list of quick actions.

use fluent_core::ThemeProvider as _;
use fluent_primitives::{Label, LabelSize, TextInput};
use gpui::{
    Context, Entity, IntoElement, KeyDownEvent, Render, SharedString, WeakEntity, Window, deferred,
    div, prelude::*, px,
};

use crate::screens::main_screen::shortcut;
use crate::widgets::sidebar::muted;

/// One available action shown in the palette.
#[derive(Clone, Debug)]
pub struct PaletteItem {
    pub id: &'static str,
    pub label: &'static str,
    pub shortcut: Option<&'static str>,
    pub category: &'static str,
}

/// Fired when the user picks an action or dismisses the palette.
#[derive(Clone, Debug)]
pub enum PaletteEvent {
    Select(&'static str),
    Dismiss,
}

impl gpui::EventEmitter<PaletteEvent> for CommandPalette {}

pub struct CommandPalette {
    items: Vec<PaletteItem>,
    filtered: Vec<usize>,
    selected: usize,
    query: String,
    input: Entity<TextInput>,
}

impl CommandPalette {
    #[must_use]
    pub fn new(items: Vec<PaletteItem>, cx: &mut Context<Self>) -> Self {
        let weak: WeakEntity<Self> = cx.weak_entity();
        let input = cx.new(|_| {
            TextInput::new()
                .placeholder("Type a command…")
                .on_change(move |text, app| {
                    let _ = weak.update(app, |palette, cx| palette.set_query(text.to_string(), cx));
                })
        });
        let filtered: Vec<usize> = (0..items.len()).collect();
        Self {
            items,
            filtered,
            selected: 0,
            query: String::new(),
            input,
        }
    }

    fn set_query(&mut self, query: String, cx: &mut Context<Self>) {
        self.query = query;
        self.refilter();
        cx.notify();
    }

    fn refilter(&mut self) {
        let q = self.query.to_lowercase();
        self.filtered = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                q.is_empty()
                    || item.label.to_lowercase().contains(&q)
                    || item.category.to_lowercase().contains(&q)
            })
            .map(|(i, _)| i)
            .collect();
        self.selected = 0;
    }

    fn select_current(&mut self, cx: &mut Context<Self>) {
        if let Some(&idx) = self.filtered.get(self.selected) {
            cx.emit(PaletteEvent::Select(self.items[idx].id));
        }
    }

    fn move_up(&mut self, cx: &mut Context<Self>) {
        if self.selected > 0 {
            self.selected -= 1;
            cx.notify();
        }
    }

    fn move_down(&mut self, cx: &mut Context<Self>) {
        if self.selected + 1 < self.filtered.len() {
            self.selected += 1;
            cx.notify();
        }
    }
}

impl Render for CommandPalette {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let me = cx.entity();
        let theme = cx.theme();
        let colors = theme.colors.clone();
        let radius = px(theme.radii.lg);
        let dim = muted(&colors);

        let dismiss = me.clone();
        let key_me = me.clone();

        let mut list = div()
            .id("palette-list")
            .flex()
            .flex_col()
            .max_h(px(320.0))
            .overflow_y_scroll();
        for (row, &item_idx) in self.filtered.iter().enumerate() {
            let item = &self.items[item_idx];
            let is_selected = row == self.selected;
            let click_me = me.clone();
            let id = item.id;
            let mut entry = div()
                .id(SharedString::from(format!("palette-{}", item.id)))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .px_3()
                .py_1()
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    click_me.update(cx, |palette, cx| {
                        if let Some(pos) = palette
                            .filtered
                            .iter()
                            .position(|&i| palette.items[i].id == id)
                        {
                            palette.selected = pos;
                            palette.select_current(cx);
                        }
                    });
                });
            if is_selected {
                entry = entry.bg(colors.subtle_hover);
            }
            entry = entry
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .items_center()
                        .child(
                            Label::new(item.category)
                                .size(LabelSize::Caption)
                                .color(dim),
                        )
                        .child(Label::new(item.label).size(LabelSize::Body)),
                )
                .children(
                    item.shortcut
                        .map(|s| Label::new(s).size(LabelSize::Caption).color(dim)),
                );
            list = list.child(entry);
        }

        if self.filtered.is_empty() {
            list = list.child(
                div().px_3().py_2().child(
                    Label::new("No matching commands")
                        .size(LabelSize::Caption)
                        .color(dim),
                ),
            );
        }

        deferred(
            div()
                .id("command-palette-backdrop")
                .absolute()
                .inset_0()
                .flex()
                .justify_center()
                .pt(px(80.0))
                .bg(gpui::hsla(0.0, 0.0, 0.0, 0.3))
                .on_click(move |_, _, cx| {
                    dismiss.update(cx, |_, cx| cx.emit(PaletteEvent::Dismiss));
                })
                .child(
                    div()
                        .id("command-palette")
                        .w(px(480.0))
                        .max_h(px(400.0))
                        .flex()
                        .flex_col()
                        .rounded(radius)
                        .bg(colors.surface)
                        .border_1()
                        .border_color(colors.stroke_neutral_subtle)
                        .shadow_lg()
                        .occlude()
                        .on_key_down(move |event: &KeyDownEvent, _, cx| {
                            match event.keystroke.key.as_str() {
                                "escape" => {
                                    key_me.update(cx, |_, cx| cx.emit(PaletteEvent::Dismiss));
                                    cx.stop_propagation();
                                }
                                "enter" => {
                                    key_me.update(cx, |p, cx| p.select_current(cx));
                                    cx.stop_propagation();
                                }
                                "up" => {
                                    key_me.update(cx, |p, cx| p.move_up(cx));
                                    cx.stop_propagation();
                                }
                                "down" => {
                                    key_me.update(cx, |p, cx| p.move_down(cx));
                                    cx.stop_propagation();
                                }
                                _ => {}
                            }
                        })
                        .child(div().px_3().pt_3().pb_1().child(self.input.clone()))
                        .child(div().h(px(1.0)).bg(colors.stroke_neutral_subtle))
                        .child(list),
                ),
        )
    }
}

/// The default set of palette actions. The shell maps each `id` to a command.
#[must_use]
pub fn default_items() -> Vec<PaletteItem> {
    vec![
        PaletteItem {
            id: "add-torrent",
            label: "Add torrent file…",
            shortcut: Some("Ctrl+O"),
            category: "File",
        },
        PaletteItem {
            id: "add-magnet",
            label: "Add magnet link…",
            shortcut: None,
            category: "File",
        },
        PaletteItem {
            id: "start",
            label: "Start selected",
            shortcut: None,
            category: "Edit",
        },
        PaletteItem {
            id: "pause",
            label: "Pause selected",
            shortcut: None,
            category: "Edit",
        },
        PaletteItem {
            id: "delete",
            label: "Delete selected…",
            shortcut: Some("Delete"),
            category: "Edit",
        },
        PaletteItem {
            id: "select-all",
            label: "Select all",
            shortcut: Some("Ctrl+A"),
            category: "Edit",
        },
        PaletteItem {
            id: "refresh",
            label: "Refresh",
            shortcut: Some("F5"),
            category: "Edit",
        },
        PaletteItem {
            id: "force-start",
            label: "Force start selected",
            shortcut: Some(shortcut::FORCE_START),
            category: "Torrent",
        },
        PaletteItem {
            id: "reannounce",
            label: "Force reannounce selected",
            shortcut: Some(shortcut::REANNOUNCE),
            category: "Torrent",
        },
        PaletteItem {
            id: "queue-top",
            label: "Move to top of queue",
            shortcut: Some(shortcut::QUEUE_TOP),
            category: "Torrent",
        },
        PaletteItem {
            id: "queue-up",
            label: "Move up in queue",
            shortcut: Some(shortcut::QUEUE_UP),
            category: "Torrent",
        },
        PaletteItem {
            id: "queue-down",
            label: "Move down in queue",
            shortcut: Some(shortcut::QUEUE_DOWN),
            category: "Torrent",
        },
        PaletteItem {
            id: "queue-bottom",
            label: "Move to bottom of queue",
            shortcut: Some(shortcut::QUEUE_BOTTOM),
            category: "Torrent",
        },
        PaletteItem {
            id: "limits",
            label: "Torrent limits…",
            shortcut: Some(shortcut::LIMITS),
            category: "Torrent",
        },
        PaletteItem {
            id: "sequential",
            label: "Toggle sequential download",
            shortcut: Some(shortcut::SEQUENTIAL),
            category: "Torrent",
        },
        PaletteItem {
            id: "first-last",
            label: "Toggle first and last pieces first",
            shortcut: Some(shortcut::FIRST_LAST),
            category: "Torrent",
        },
        PaletteItem {
            id: "super-seeding",
            label: "Toggle super seeding",
            shortcut: None,
            category: "Torrent",
        },
        PaletteItem {
            id: "set-location",
            label: "Set location…",
            shortcut: None,
            category: "Torrent",
        },
        PaletteItem {
            id: "open-folder",
            label: "Open containing folder",
            shortcut: Some(shortcut::OPEN_FOLDER),
            category: "Torrent",
        },
        PaletteItem {
            id: "export-torrent",
            label: "Export .torrent…",
            shortcut: Some(shortcut::EXPORT),
            category: "Torrent",
        },
        PaletteItem {
            id: "copy-hash",
            label: "Copy info hash",
            shortcut: Some(shortcut::COPY_HASH),
            category: "Torrent",
        },
        PaletteItem {
            id: "toggle-alt-speed",
            label: "Toggle alternative speed",
            shortcut: None,
            category: "Speed",
        },
        PaletteItem {
            id: "show-torrents",
            label: "Torrents",
            shortcut: None,
            category: "View",
        },
        PaletteItem {
            id: "show-rss",
            label: "RSS",
            shortcut: None,
            category: "View",
        },
        PaletteItem {
            id: "show-settings",
            label: "Settings",
            shortcut: None,
            category: "View",
        },
        PaletteItem {
            id: "toggle-sidebar",
            label: "Toggle sidebar",
            shortcut: None,
            category: "View",
        },
        PaletteItem {
            id: "filter-all",
            label: "All torrents",
            shortcut: None,
            category: "Filter",
        },
        PaletteItem {
            id: "filter-live",
            label: "Live",
            shortcut: None,
            category: "Filter",
        },
        PaletteItem {
            id: "filter-paused",
            label: "Paused",
            shortcut: None,
            category: "Filter",
        },
        PaletteItem {
            id: "filter-stopped",
            label: "Stopped",
            shortcut: None,
            category: "Filter",
        },
        PaletteItem {
            id: "filter-checking",
            label: "Checking",
            shortcut: None,
            category: "Filter",
        },
        PaletteItem {
            id: "switch-connection",
            label: "Switch daemon connection…",
            shortcut: None,
            category: "Tools",
        },
        PaletteItem {
            id: "about",
            label: "About rustTorrent",
            shortcut: None,
            category: "Help",
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn filtering_narrows_the_list(cx: &mut gpui::TestAppContext) {
        let palette = cx.new(|cx| CommandPalette::new(default_items(), cx));
        palette.read_with(cx, |p, _| {
            assert_eq!(p.filtered.len(), default_items().len());
        });
        palette.update(cx, |p, cx| p.set_query("torrent".into(), cx));
        palette.read_with(cx, |p, _| {
            assert!(p.filtered.len() < default_items().len());
            assert!(p.filtered.len() >= 2); // "Add torrent file" and "All torrents"
        });
    }

    #[gpui::test]
    fn arrow_keys_move_selection(cx: &mut gpui::TestAppContext) {
        let palette = cx.new(|cx| CommandPalette::new(default_items(), cx));
        palette.read_with(cx, |p, _| assert_eq!(p.selected, 0));
        palette.update(cx, |p, cx| p.move_down(cx));
        palette.read_with(cx, |p, _| assert_eq!(p.selected, 1));
        palette.update(cx, |p, cx| p.move_up(cx));
        palette.read_with(cx, |p, _| assert_eq!(p.selected, 0));
        // Can't go above 0
        palette.update(cx, |p, cx| p.move_up(cx));
        palette.read_with(cx, |p, _| assert_eq!(p.selected, 0));
    }

    #[gpui::test]
    fn empty_query_matches_all(cx: &mut gpui::TestAppContext) {
        let palette = cx.new(|cx| CommandPalette::new(default_items(), cx));
        palette.update(cx, |p, cx| p.set_query("xyz-no-match".into(), cx));
        palette.read_with(cx, |p, _| assert!(p.filtered.is_empty()));
        palette.update(cx, |p, cx| p.set_query(String::new(), cx));
        palette.read_with(cx, |p, _| {
            assert_eq!(p.filtered.len(), default_items().len());
        });
    }
}
