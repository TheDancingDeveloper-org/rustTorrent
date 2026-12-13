//! Per-torrent "Limits…" dialog: download and upload speed caps plus share limits
//! (ratio, seeding time, inactive seeding time). Applies to every selected torrent.

use fluent_layout::{MessageBar, MessageIntent};
use fluent_primitives::{Button, ButtonAppearance, Label, TextInput};
use gpui::{
    Context, Entity, EventEmitter, IntoElement, KeyDownEvent, Render, Window, div, prelude::*,
};
use rtbit_client::{CategoryLimits, TorrentRateLimits, TorrentShareLimits};

use crate::widgets::modal;

/// What the dialog saves: one speed and one share limit, sent to every target.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TorrentLimits {
    pub rate: TorrentRateLimits,
    pub share: TorrentShareLimits,
}

#[derive(Clone, Debug, PartialEq)]
pub enum LimitsDialogEvent {
    Submit(TorrentLimits),
    Cancel,
}

pub struct LimitsDialog {
    count: usize,
    download: Entity<TextInput>,
    upload: Entity<TextInput>,
    ratio: Entity<TextInput>,
    seeding: Entity<TextInput>,
    inactive: Entity<TextInput>,
    error: Option<String>,
    submitted: bool,
}

impl EventEmitter<LimitsDialogEvent> for LimitsDialog {}

/// Parse a KiB/s field. Blank or 0 is unlimited.
fn parse_kib(text: &str, what: &str) -> Result<Option<u32>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let kib: u32 = text
        .parse()
        .map_err(|_| format!("{what} must be a whole number of KiB/s."))?;
    if kib == 0 {
        return Ok(None);
    }
    kib.checked_mul(1024)
        .map(Some)
        .ok_or_else(|| format!("{what} is too large."))
}

/// Validate the five fields. Blank means no limit. A blank inactive time clears
/// the torrent's inactive limit (it is sent as 0), so the dialog shows what it saves.
pub fn build_limits(
    download: &str,
    upload: &str,
    ratio: &str,
    seeding: &str,
    inactive: &str,
) -> Result<TorrentLimits, String> {
    let rate = TorrentRateLimits {
        download_bps: parse_kib(download, "Download limit")?,
        upload_bps: parse_kib(upload, "Upload limit")?,
    };
    let share = CategoryLimits::parse(ratio, seeding, inactive)?;
    Ok(TorrentLimits {
        rate,
        share: TorrentShareLimits {
            ratio_limit: share.ratio.filter(|r| *r > 0.0),
            time_limit_secs: share.seeding_minutes.map(|m| m * 60).filter(|s| *s > 0),
            inactive_time_limit_secs: Some(share.inactive_minutes.map_or(0, |m| m * 60)),
        },
    })
}

fn kib_text(bps: Option<u32>) -> String {
    bps.map(|b| (b / 1024).max(1).to_string())
        .unwrap_or_default()
}

fn minutes_text(secs: Option<u64>) -> String {
    secs.filter(|s| *s > 0)
        .map(|s| (s / 60).to_string())
        .unwrap_or_default()
}

impl LimitsDialog {
    /// `current` prefills the fields (the first target's limits); `count` is how many
    /// torrents the save applies to.
    pub fn new(count: usize, current: Option<TorrentLimits>, cx: &mut Context<Self>) -> Self {
        let rate = current.map(|c| c.rate).unwrap_or_default();
        let share = current.map(|c| c.share).unwrap_or_default();
        let input = |cx: &mut Context<Self>, placeholder: &'static str, value: String| {
            cx.new(|_| TextInput::new().placeholder(placeholder).value(value))
        };
        Self {
            count,
            download: input(cx, "unlimited", kib_text(rate.download_bps)),
            upload: input(cx, "unlimited", kib_text(rate.upload_bps)),
            ratio: input(
                cx,
                "no limit",
                share.ratio_limit.map(|r| r.to_string()).unwrap_or_default(),
            ),
            seeding: input(cx, "no limit", minutes_text(share.time_limit_secs)),
            inactive: input(cx, "no limit", minutes_text(share.inactive_time_limit_secs)),
            error: None,
            submitted: false,
        }
    }

    pub fn set_error(&mut self, error: String, cx: &mut Context<Self>) {
        self.error = Some(error);
        self.submitted = false;
        cx.notify();
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if self.submitted {
            return;
        }
        match build_limits(
            self.download.read(cx).text(),
            self.upload.read(cx).text(),
            self.ratio.read(cx).text(),
            self.seeding.read(cx).text(),
            self.inactive.read(cx).text(),
        ) {
            Ok(limits) => {
                self.submitted = true;
                self.error = None;
                cx.emit(LimitsDialogEvent::Submit(limits));
            }
            Err(error) => self.set_error(error, cx),
        }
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

impl Render for LimitsDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cancel = cx.entity();
        let submit = cx.entity();
        let title = if self.count == 1 {
            "Torrent limits".to_owned()
        } else {
            format!("Limits for {} torrents", self.count)
        };
        let mut card = modal::card(title, None, 480.0, cx)
            .child(field("Download limit, KiB/s", self.download.clone()))
            .child(field("Upload limit, KiB/s", self.upload.clone()))
            .child(field("Ratio limit", self.ratio.clone()))
            .child(field("Seeding time limit, minutes", self.seeding.clone()))
            .child(field(
                "Inactive seeding time limit, minutes",
                self.inactive.clone(),
            ));
        if let Some(error) = &self.error {
            card = card.child(MessageBar::new(error.clone()).intent(MessageIntent::Error));
        }
        let card =
            card.child(
                modal::actions()
                    .child(Button::new("limits-cancel").label("Cancel").on_click(
                        move |_, _, app| {
                            cancel.update(app, |_, cx| cx.emit(LimitsDialogEvent::Cancel));
                        },
                    ))
                    .child(
                        Button::new("limits-save")
                            .label("Save")
                            .appearance(ButtonAppearance::Accent)
                            .on_click(move |_, _, app| {
                                submit.update(app, |dialog, cx| dialog.submit(cx));
                            }),
                    ),
            );
        let keys = div().id("limits-dialog").capture_key_down(cx.listener(
            |dialog, event: &KeyDownEvent, _, cx| match event.keystroke.key.as_str() {
                "escape" => {
                    cx.emit(LimitsDialogEvent::Cancel);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_fields_are_unlimited_and_clear_inactive() {
        let limits = build_limits("", " ", "", "", "").unwrap();
        assert_eq!(limits.rate, TorrentRateLimits::default());
        assert_eq!(limits.share.ratio_limit, None);
        assert_eq!(limits.share.time_limit_secs, None);
        assert_eq!(limits.share.inactive_time_limit_secs, Some(0));
    }

    #[test]
    fn fields_convert_to_bytes_and_seconds() {
        let limits = build_limits("100", "0", "1.5", "60", "10").unwrap();
        assert_eq!(limits.rate.download_bps, Some(100 * 1024));
        assert_eq!(limits.rate.upload_bps, None);
        assert_eq!(limits.share.ratio_limit, Some(1.5));
        assert_eq!(limits.share.time_limit_secs, Some(3600));
        assert_eq!(limits.share.inactive_time_limit_secs, Some(600));
    }

    #[test]
    fn bad_fields_are_rejected() {
        assert!(build_limits("x", "", "", "", "").is_err());
        assert!(build_limits("", "-5", "", "", "").is_err());
        assert!(build_limits("", "", "-1", "", "").is_err());
        assert!(build_limits("", "", "", "1.5", "").is_err());
        assert!(build_limits("9999999", "", "", "", "").is_err());
    }

    #[test]
    fn prefill_text_round_trips() {
        assert_eq!(kib_text(Some(2048)), "2");
        assert_eq!(kib_text(None), "");
        assert_eq!(minutes_text(Some(600)), "10");
        assert_eq!(minutes_text(Some(0)), "");
    }
}
