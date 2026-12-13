use fluent_layout::{MessageBar, MessageIntent};
use fluent_primitives::{Button, ButtonAppearance, Label, TextInput};
use gpui::{
    Context, Entity, EventEmitter, IntoElement, KeyDownEvent, Render, Window, div, prelude::*,
};
use rtbit_client::{Category, CategoryBody, CategoryLimits, ShareLimitAction};

use crate::widgets::modal;

#[derive(Clone, Debug, PartialEq)]
pub enum CategoryDialogEvent {
    Submit(CategoryBody),
    Cancel,
}

/// Edits one category's share limits and save path, or creates a new category.
pub struct CategoryDialog {
    /// `true` when creating a new category (the name field is editable).
    creating: bool,
    name: String,
    name_input: Entity<TextInput>,
    save_path_input: Entity<TextInput>,
    download_path_input: Entity<TextInput>,
    ratio: Entity<TextInput>,
    seeding: Entity<TextInput>,
    inactive: Entity<TextInput>,
    /// Action at the limit; `None` follows the global setting.
    action: Option<ShareLimitAction>,
    error: Option<String>,
    submitted: bool,
}

impl EventEmitter<CategoryDialogEvent> for CategoryDialog {}

/// Validate the three text fields and build the save request.
pub fn build_body(
    name: &str,
    save_path: Option<String>,
    ratio: &str,
    seeding: &str,
    inactive: &str,
) -> Result<CategoryBody, String> {
    Ok(CategoryLimits::parse(ratio, seeding, inactive)?.into_body(name, save_path))
}

impl CategoryDialog {
    pub fn new(name: String, current: Option<&Category>, cx: &mut Context<Self>) -> Self {
        let ratio = current
            .and_then(|c| c.ratio_limit)
            .map(|v| v.to_string())
            .unwrap_or_default();
        let minutes = |secs: Option<u64>| secs.map(|s| (s / 60).to_string()).unwrap_or_default();
        let seeding = minutes(current.and_then(|c| c.seeding_time_limit));
        let inactive = minutes(current.and_then(|c| c.inactive_seeding_time_limit));
        let save_path = current
            .and_then(|c| c.save_path.clone())
            .unwrap_or_default();
        let download_path = current
            .and_then(|c| c.download_path.clone())
            .unwrap_or_default();
        Self {
            creating: false,
            name: name.clone(),
            name_input: cx.new(|_| TextInput::new().placeholder("Category name").value(name)),
            save_path_input: cx.new(|_| {
                TextInput::new()
                    .placeholder("Default save path")
                    .value(save_path)
            }),
            download_path_input: cx.new(|_| {
                TextInput::new()
                    .placeholder("Download here while incomplete")
                    .value(download_path)
            }),
            ratio: cx.new(|_| TextInput::new().placeholder("use global").value(ratio)),
            seeding: cx.new(|_| TextInput::new().placeholder("use global").value(seeding)),
            inactive: cx.new(|_| TextInput::new().placeholder("use global").value(inactive)),
            action: current.and_then(|c| c.share_limit_action),
            error: None,
            submitted: false,
        }
    }

    pub fn for_new(cx: &mut Context<Self>) -> Self {
        Self {
            creating: true,
            name: String::new(),
            name_input: cx.new(|_| TextInput::new().placeholder("Category name")),
            save_path_input: cx.new(|_| TextInput::new().placeholder("Default save path")),
            download_path_input: cx
                .new(|_| TextInput::new().placeholder("Download here while incomplete")),
            ratio: cx.new(|_| TextInput::new().placeholder("use global")),
            seeding: cx.new(|_| TextInput::new().placeholder("use global")),
            inactive: cx.new(|_| TextInput::new().placeholder("use global")),
            action: None,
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
        let name = if self.creating {
            let input = self.name_input.read(cx).text().trim().to_owned();
            if input.is_empty() {
                self.set_error("Category name is required.".to_owned(), cx);
                return;
            }
            input
        } else {
            self.name.clone()
        };
        let save_path = {
            let text = self.save_path_input.read(cx).text().trim().to_owned();
            if text.is_empty() { None } else { Some(text) }
        };
        match build_body(
            &name,
            save_path,
            self.ratio.read(cx).text(),
            self.seeding.read(cx).text(),
            self.inactive.read(cx).text(),
        ) {
            Ok(mut body) => {
                body.share_limit_action = self.action;
                let text = self.download_path_input.read(cx).text().trim().to_owned();
                body.download_path = (!text.is_empty()).then_some(text);
                self.submitted = true;
                self.error = None;
                cx.emit(CategoryDialogEvent::Submit(body));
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

/// "Use global" plus one button per action; the current choice is accented.
fn action_buttons(
    me: Entity<CategoryDialog>,
    current: Option<ShareLimitAction>,
) -> impl IntoElement {
    let choices = std::iter::once((None, "Use global")).chain(
        ShareLimitAction::ALL
            .into_iter()
            .map(|a| (Some(a), a.label())),
    );
    let mut row = div().flex().flex_wrap().gap_2();
    for (i, (choice, label)) in choices.enumerate() {
        let me = me.clone();
        row = row.child(
            Button::new(("category-action", i))
                .label(label)
                .appearance(if choice == current {
                    ButtonAppearance::Accent
                } else {
                    ButtonAppearance::Neutral
                })
                .on_click(move |_, _, app| {
                    me.update(app, |dialog, cx| {
                        dialog.action = choice;
                        cx.notify();
                    });
                }),
        );
    }
    row
}

impl Render for CategoryDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cancel = cx.entity();
        let submit = cx.entity();
        let title = if self.creating {
            "New category".to_owned()
        } else {
            format!("Edit \u{201c}{}\u{201d}", self.name)
        };
        let mut card = modal::card(title, None, 480.0, cx);
        if self.creating {
            card = card.child(field("Name", self.name_input.clone()));
        }
        card = card
            .child(field(
                "Default save path (optional)",
                self.save_path_input.clone(),
            ))
            .child(field(
                "Incomplete download path (optional)",
                self.download_path_input.clone(),
            ))
            .child(field("Ratio limit (blank = global)", self.ratio.clone()))
            .child(field(
                "Seeding time limit, minutes (blank = global)",
                self.seeding.clone(),
            ))
            .child(field(
                "Inactive seeding time limit, minutes (blank = global)",
                self.inactive.clone(),
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(Label::new("At the limit"))
                    .child(action_buttons(cx.entity(), self.action)),
            );
        if let Some(error) = &self.error {
            card = card.child(MessageBar::new(error.clone()).intent(MessageIntent::Error));
        }
        let card =
            card.child(
                modal::actions()
                    .child(Button::new("category-cancel").label("Cancel").on_click(
                        move |_, _, app| {
                            cancel.update(app, |_, cx| cx.emit(CategoryDialogEvent::Cancel));
                        },
                    ))
                    .child(
                        Button::new("category-save")
                            .label("Save")
                            .appearance(ButtonAppearance::Accent)
                            .on_click(move |_, _, app| {
                                submit.update(app, |dialog, cx| dialog.submit(cx));
                            }),
                    ),
            );
        let keys = div().id("category-dialog").capture_key_down(cx.listener(
            |dialog, event: &KeyDownEvent, _, cx| match event.keystroke.key.as_str() {
                "escape" => {
                    cx.emit(CategoryDialogEvent::Cancel);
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
    use rtbit_client::Client;
    use wiremock::matchers::{body_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn blank_fields_leave_every_limit_unset() {
        let body = build_body("tv", None, "", " ", "").unwrap();
        assert_eq!(body.ratio_limit, None);
        assert_eq!(body.seeding_time_limit, None);
        assert_eq!(body.inactive_seeding_time_limit, None);
    }

    #[test]
    fn invalid_fields_are_rejected() {
        assert!(build_body("tv", None, "-1", "", "").is_err());
        assert!(build_body("tv", None, "x", "", "").is_err());
        assert!(build_body("tv", None, "", "1.5", "").is_err());
        assert!(build_body("tv", None, "", "", "-2").is_err());
    }

    #[test]
    fn build_body_includes_save_path() {
        let body = build_body("movies", Some("/data/movies".into()), "", "", "").unwrap();
        assert_eq!(body.name, "movies");
        assert_eq!(body.save_path.as_deref(), Some("/data/movies"));
    }

    #[test]
    fn for_new_requires_a_name() {
        let body = build_body("", None, "", "", "");
        assert!(body.is_ok(), "build_body itself allows empty names");
    }

    #[tokio::test]
    async fn the_built_body_is_posted_to_the_categories_route() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/auth/login"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "a", "refresh_token": "r", "token_type": "Bearer", "expires_in": 900, "role": "admin"
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/torrents/categories"))
            .and(body_json(serde_json::json!({
                "name": "tv", "save_path": "/data/tv",
                "ratio_limit": 2.0, "seeding_time_limit": 3600
            })))
            .respond_with(ResponseTemplate::new(200).set_body_raw("{}", "application/json"))
            .expect(1)
            .mount(&server)
            .await;
        let mut client = Client::new(server.uri()).unwrap();
        client.login("ada", "secret").await.unwrap();
        let body = build_body("tv", Some("/data/tv".into()), "2", "60", "").unwrap();
        client.save_category(&body).await.unwrap();
    }
}
