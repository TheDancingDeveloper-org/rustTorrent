//! The window's command model: the menu bar and the toolbar are two views of one list of
//! commands, and each command's enablement follows the current screen and selection.
//!
//! Nothing here runs a command. The shell maps a [`Command`] to the same handler the
//! keyboard shortcut or context menu uses, so there is one code path per command.

use rtbit_ui_core::Screen;

/// One user command reachable from the menu bar and/or the toolbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    AddFile,
    AddMagnet,
    Exit,
    Start,
    Pause,
    Delete,
    SelectAll,
    ShowTorrents,
    ShowRss,
    ShowSettings,
    /// Settings from Tools and the toolbar (the View radio is `ShowSettings`).
    OpenSettings,
    Refresh,
    DesktopSettings,
    About,
}

/// What decides whether a command is enabled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Context {
    pub screen: Screen,
    /// A torrent is selected or marked on the Torrents screen.
    pub has_selection: bool,
}

impl Context {
    /// Signed in: any screen but the pre-login ones.
    #[must_use]
    pub fn connected(self) -> bool {
        !matches!(self.screen, Screen::Connect | Screen::Setup)
    }

    /// The Torrents screen, where the row commands and the filter box live.
    #[must_use]
    pub fn on_torrents(self) -> bool {
        self.screen == Screen::Main
    }
}

impl Command {
    /// Menu label (with the ellipsis for commands that open a dialog) and toolbar tooltip.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::AddFile => "Add torrent file…",
            Self::AddMagnet => "Add magnet link…",
            Self::Exit => "Exit",
            Self::Start => "Start",
            Self::Pause => "Pause",
            Self::Delete => "Delete…",
            Self::SelectAll => "Select all",
            Self::ShowTorrents => "Torrents",
            Self::ShowRss => "RSS",
            Self::ShowSettings | Self::OpenSettings => "Settings",
            Self::Refresh => "Refresh",
            Self::DesktopSettings => "Desktop settings",
            Self::About => "About rustTorrent",
        }
    }

    /// Fluent SVG icon for the toolbar; `None` for menu-only commands.
    #[must_use]
    pub fn icon(self) -> Option<&'static str> {
        match self {
            Self::AddFile => Some("icons/add.svg"),
            Self::AddMagnet => Some("icons/link.svg"),
            Self::Start => Some("icons/play.svg"),
            Self::Pause => Some("icons/pause.svg"),
            Self::Delete => Some("icons/dismiss.svg"),
            Self::OpenSettings => Some("icons/settings.svg"),
            _ => None,
        }
    }

    /// The shortcut shown in the menu, as bound in `main_screen::bind_keys`.
    #[must_use]
    pub fn shortcut(self) -> Option<&'static str> {
        match self {
            Self::AddFile => Some("Ctrl+O"),
            Self::Delete => Some("Delete"),
            Self::SelectAll => Some("Ctrl+A"),
            Self::Refresh => Some("F5"),
            Self::Exit => Some("Alt+F4"),
            _ => None,
        }
    }

    /// Whether the command applies in `ctx`.
    #[must_use]
    pub fn enabled(self, ctx: Context) -> bool {
        match self {
            // Always available, signed in or not.
            Self::Exit | Self::About | Self::ShowTorrents | Self::ShowRss | Self::ShowSettings => {
                true
            }
            Self::AddFile | Self::AddMagnet | Self::OpenSettings | Self::DesktopSettings => {
                ctx.connected()
            }
            Self::SelectAll | Self::Refresh => ctx.connected() && ctx.on_torrents(),
            Self::Start | Self::Pause | Self::Delete => {
                ctx.connected() && ctx.on_torrents() && ctx.has_selection
            }
        }
    }
}

/// One slot of the toolbar, left to right. The filter box follows, right-aligned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    Command(Command),
    Separator,
}

/// One entry of a menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    Item(Command),
    /// A radio item marking the current screen.
    Radio(Command),
    Separator,
}

/// The menu bar: label (with the `&` access-key marker) and entries.
pub const MENUS: [(&str, &[Entry]); 5] = [
    (
        "&File",
        &[
            Entry::Item(Command::AddFile),
            Entry::Item(Command::AddMagnet),
            Entry::Separator,
            Entry::Item(Command::Exit),
        ],
    ),
    (
        "&Edit",
        &[
            Entry::Item(Command::Start),
            Entry::Item(Command::Pause),
            Entry::Item(Command::Delete),
            Entry::Separator,
            Entry::Item(Command::SelectAll),
        ],
    ),
    (
        "&View",
        &[
            Entry::Radio(Command::ShowTorrents),
            Entry::Radio(Command::ShowRss),
            Entry::Radio(Command::ShowSettings),
            Entry::Separator,
            Entry::Item(Command::Refresh),
        ],
    ),
    (
        "&Tools",
        &[
            Entry::Item(Command::OpenSettings),
            Entry::Item(Command::DesktopSettings),
        ],
    ),
    ("&Help", &[Entry::Item(Command::About)]),
];

impl Command {
    /// The screen a View radio item stands for.
    #[must_use]
    pub fn screen(self) -> Option<Screen> {
        match self {
            Self::ShowTorrents => Some(Screen::Main),
            Self::ShowRss => Some(Screen::Rss),
            Self::ShowSettings => Some(Screen::Settings),
            _ => None,
        }
    }
}

/// The toolbar layout.
pub const TOOLBAR: [Slot; 9] = [
    Slot::Command(Command::AddFile),
    Slot::Command(Command::AddMagnet),
    Slot::Separator,
    Slot::Command(Command::Start),
    Slot::Command(Command::Pause),
    Slot::Separator,
    Slot::Command(Command::Delete),
    Slot::Separator,
    Slot::Command(Command::OpenSettings),
];

/// Whether the filter box is shown (it filters the torrent table only).
#[must_use]
pub fn filter_visible(ctx: Context) -> bool {
    ctx.connected() && ctx.on_torrents()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREENS: [Screen; 5] = [
        Screen::Connect,
        Screen::Setup,
        Screen::Main,
        Screen::Rss,
        Screen::Settings,
    ];

    #[test]
    fn row_commands_need_the_torrents_screen_and_a_selection() {
        for screen in SCREENS {
            for has_selection in [false, true] {
                let ctx = Context {
                    screen,
                    has_selection,
                };
                let want = screen == Screen::Main && has_selection;
                for command in [Command::Start, Command::Pause, Command::Delete] {
                    assert_eq!(command.enabled(ctx), want, "{command:?} on {ctx:?}");
                }
            }
        }
    }

    #[test]
    fn add_and_settings_work_from_every_signed_in_screen() {
        for screen in SCREENS {
            let ctx = Context {
                screen,
                has_selection: false,
            };
            for command in [
                Command::AddFile,
                Command::AddMagnet,
                Command::OpenSettings,
                Command::DesktopSettings,
            ] {
                assert_eq!(command.enabled(ctx), ctx.connected(), "{command:?} {ctx:?}");
            }
        }
    }

    #[test]
    fn disconnected_only_exit_about_and_view_are_enabled() {
        let all = [
            Command::AddFile,
            Command::AddMagnet,
            Command::Exit,
            Command::Start,
            Command::Pause,
            Command::Delete,
            Command::SelectAll,
            Command::ShowTorrents,
            Command::ShowRss,
            Command::ShowSettings,
            Command::OpenSettings,
            Command::Refresh,
            Command::DesktopSettings,
            Command::About,
        ];
        for screen in [Screen::Connect, Screen::Setup] {
            for has_selection in [false, true] {
                let ctx = Context {
                    screen,
                    has_selection,
                };
                let enabled: Vec<_> = all.into_iter().filter(|c| c.enabled(ctx)).collect();
                assert_eq!(
                    enabled,
                    [
                        Command::Exit,
                        Command::ShowTorrents,
                        Command::ShowRss,
                        Command::ShowSettings,
                        Command::About
                    ],
                    "{ctx:?}"
                );
                assert!(!filter_visible(ctx));
            }
        }
    }

    #[test]
    fn the_filter_shows_only_on_the_torrents_screen() {
        for screen in SCREENS {
            let ctx = Context {
                screen,
                has_selection: false,
            };
            assert_eq!(filter_visible(ctx), screen == Screen::Main, "{screen:?}");
        }
    }

    #[test]
    fn every_toolbar_item_has_a_label_and_an_icon() {
        let commands: Vec<_> = TOOLBAR
            .iter()
            .filter_map(|slot| match slot {
                Slot::Command(command) => Some(*command),
                Slot::Separator => None,
            })
            .collect();
        assert_eq!(commands.len(), 6);
        for command in commands {
            assert!(!command.label().trim().is_empty(), "{command:?}");
            assert!(command.icon().is_some(), "{command:?} needs an icon");
        }
    }
}
