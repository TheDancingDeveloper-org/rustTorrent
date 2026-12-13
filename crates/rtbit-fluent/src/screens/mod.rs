//! Screens the shell routes to. Each owns its own form state and talks to the daemon only through the bridge.

pub mod add_dialog;
pub mod autobrr;
pub mod bulk_edit_dialog;
pub mod category_dialog;
pub mod connect;
pub mod desktop_settings;
pub mod detail;
pub mod limits_dialog;
pub mod main_screen;
pub mod rss;
pub mod settings;
pub mod torrent_edit_dialog;

pub use main_screen::MainScreen;
