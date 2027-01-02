//! Outbound notifications for RSS episode downloads (Webhook, Pushover, Pushbullet).

use std::time::Duration;

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

const NOTIFY_TIMEOUT: Duration = Duration::from_secs(10);
const PUSHOVER_API_URL: &str = "https://api.pushover.net/1/messages.json";
const PUSHBULLET_API_URL: &str = "https://api.pushbullet.com/v2/pushes";

/// Supported outbound notification providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationKind {
    Webhook,
    Pushover,
    Pushbullet,
}

impl NotificationKind {
    pub fn as_str(self) -> &'static str {
        match self {
            NotificationKind::Webhook => "webhook",
            NotificationKind::Pushover => "pushover",
            NotificationKind::Pushbullet => "pushbullet",
        }
    }

    pub fn from_db(s: &str) -> anyhow::Result<Self> {
        match s {
            "webhook" => Ok(NotificationKind::Webhook),
            "pushover" => Ok(NotificationKind::Pushover),
            "pushbullet" => Ok(NotificationKind::Pushbullet),
            other => bail!("unknown notification kind: {other}"),
        }
    }
}

/// Stored configuration for one notification target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationTarget {
    pub id: String,
    pub name: String,
    pub kind: NotificationKind,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Webhook endpoint URL (`http://` or `https://`).
    #[serde(default)]
    pub url: Option<String>,
    /// Pushover user or group key.
    #[serde(default)]
    pub pushover_user_key: Option<String>,
    /// Pushover application API token.
    #[serde(default)]
    pub pushover_api_token: Option<String>,
    /// Pushbullet access token.
    #[serde(default)]
    pub pushbullet_token: Option<String>,
    /// Include show name in notifications.
    #[serde(default = "default_true")]
    pub include_show: bool,
    /// Include episode marker (e.g. `S01E02`) / season & episode in notifications.
    #[serde(default = "default_true")]
    pub include_episode: bool,
    /// Include quality (e.g. `1080p`) in notifications.
    #[serde(default = "default_true")]
    pub include_quality: bool,
    /// Include release group in notifications.
    #[serde(default = "default_true")]
    pub include_release_group: bool,
    /// Include raw release title in notifications.
    #[serde(default = "default_true")]
    pub include_title: bool,
    /// Include feed name in notifications.
    #[serde(default = "default_true")]
    pub include_feed: bool,
    /// Optional custom title template (e.g. `{show} {episode}`).
    #[serde(default)]
    pub title_template: Option<String>,
    /// Optional custom message/body template (e.g. `{title} [{quality}, {group}]`).
    #[serde(default)]
    pub message_template: Option<String>,
    /// Optional custom JSON body template for Webhook targets.
    #[serde(default)]
    pub webhook_body_template: Option<String>,
}

fn default_true() -> bool {
    true
}

/// Redacted view returned by `GET /rss/notifications` so secrets are not exposed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationTargetView {
    pub id: String,
    pub name: String,
    pub kind: NotificationKind,
    pub enabled: bool,
    /// Scheme and host only (path/query/userinfo stripped so webhook secrets stay hidden).
    pub url: Option<String>,
    pub has_url: bool,
    pub has_pushover_user_key: bool,
    pub has_pushover_api_token: bool,
    pub has_pushbullet_token: bool,
    pub include_show: bool,
    pub include_episode: bool,
    pub include_quality: bool,
    pub include_release_group: bool,
    pub include_title: bool,
    pub include_feed: bool,
    pub title_template: Option<String>,
    pub message_template: Option<String>,
    pub webhook_body_template: Option<String>,
}

fn redact_webhook_url(raw: &str) -> String {
    match url::Url::parse(raw.trim()) {
        Ok(parsed) => match parsed.host_str() {
            Some(host) => match parsed.port() {
                Some(port) => format!("{}://{host}:{port}/...", parsed.scheme()),
                None => format!("{}://{host}/...", parsed.scheme()),
            },
            None => "...".to_string(),
        },
        Err(_) => "...".to_string(),
    }
}

impl From<&NotificationTarget> for NotificationTargetView {
    fn from(t: &NotificationTarget) -> Self {
        let has_url = t.url.as_deref().is_some_and(|s| !s.trim().is_empty());
        Self {
            id: t.id.clone(),
            name: t.name.clone(),
            kind: t.kind,
            enabled: t.enabled,
            url: t
                .url
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(redact_webhook_url),
            has_url,
            has_pushover_user_key: t
                .pushover_user_key
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            has_pushover_api_token: t
                .pushover_api_token
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            has_pushbullet_token: t
                .pushbullet_token
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            include_show: t.include_show,
            include_episode: t.include_episode,
            include_quality: t.include_quality,
            include_release_group: t.include_release_group,
            include_title: t.include_title,
            include_feed: t.include_feed,
            title_template: t.title_template.clone(),
            message_template: t.message_template.clone(),
            webhook_body_template: t.webhook_body_template.clone(),
        }
    }
}

/// Inputs for building an [`EpisodeNotification`].
#[derive(Debug, Clone)]
pub struct EpisodeNotificationEvent {
    pub show: String,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub title: String,
    pub feed: String,
    pub quality: Option<String>,
    pub release_group: Option<String>,
    pub category: Option<String>,
    pub torrent_id: Option<usize>,
}

/// Payload delivered for a downloaded RSS episode or release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpisodeNotification {
    pub event: String,
    pub show: String,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    /// Zero-padded marker such as `S02E05` when an episode was parsed.
    pub episode_marker: Option<String>,
    pub title: String,
    pub feed: String,
    pub quality: Option<String>,
    pub release_group: Option<String>,
    pub category: Option<String>,
    pub torrent_id: Option<usize>,
}

impl EpisodeNotification {
    pub fn for_episode(details: EpisodeNotificationEvent) -> Self {
        let episode_marker = match (details.season, details.episode) {
            (Some(s), Some(e)) => Some(format!("S{s:02}E{e:02}")),
            _ => None,
        };
        Self {
            event: "episode_added".to_string(),
            show: details.show,
            season: details.season,
            episode: details.episode,
            episode_marker,
            title: details.title,
            feed: details.feed,
            quality: details.quality,
            release_group: details.release_group,
            category: details.category,
            torrent_id: details.torrent_id,
        }
    }

    pub fn test_sample() -> Self {
        Self::for_episode(EpisodeNotificationEvent {
            show: "Example Show".to_string(),
            season: Some(1),
            episode: Some(1),
            title: "Example.Show.S01E01.1080p.WEB-DL-GRP.mkv".to_string(),
            feed: "test".to_string(),
            quality: Some("1080p".to_string()),
            release_group: Some("GRP".to_string()),
            category: Some("tv".to_string()),
            torrent_id: None,
        })
    }

    /// Short title containing the show name and episode marker (e.g. `Example Show S02E05`).
    pub fn format_title(&self) -> String {
        match &self.episode_marker {
            Some(marker) => format!("{} {marker}", self.show),
            None => self.show.clone(),
        }
    }

    /// Detailed body with optional quality/group tags, release title, and feed name.
    pub fn format_body(&self) -> String {
        let mut tags = Vec::new();
        if let Some(ref q) = self.quality
            && !q.trim().is_empty()
        {
            tags.push(q.trim());
        }
        if let Some(ref g) = self.release_group
            && !g.trim().is_empty()
        {
            tags.push(g.trim());
        }
        if tags.is_empty() {
            format!("{} (feed: {})", self.title, self.feed)
        } else {
            format!("{} [{}] (feed: {})", self.title, tags.join(", "), self.feed)
        }
    }
}

/// Render a notification title respecting `target`'s `include_*` toggles and
/// optional `title_template`.
pub fn format_title_for(target: &NotificationTarget, payload: &EpisodeNotification) -> String {
    if let Some(ref tpl) = target.title_template {
        let trimmed = tpl.trim();
        if !trimmed.is_empty() {
            return render_text_template(trimmed, payload, target);
        }
    }
    let mut parts = Vec::new();
    if target.include_show && !payload.show.trim().is_empty() {
        parts.push(payload.show.trim());
    }
    if target.include_episode
        && let Some(ref marker) = payload.episode_marker
    {
        parts.push(marker.as_str());
    }
    if parts.is_empty() {
        "RSS Download".to_string()
    } else {
        parts.join(" ")
    }
}

/// Render a notification body respecting `target`'s `include_*` toggles and
/// optional `message_template`.
pub fn format_body_for(target: &NotificationTarget, payload: &EpisodeNotification) -> String {
    if let Some(ref tpl) = target.message_template {
        let trimmed = tpl.trim();
        if !trimmed.is_empty() {
            return render_text_template(trimmed, payload, target);
        }
    }
    let mut segments = Vec::new();
    if target.include_title && !payload.title.trim().is_empty() {
        segments.push(payload.title.trim().to_string());
    }
    let mut tags = Vec::new();
    if target.include_quality
        && let Some(ref q) = payload.quality
        && !q.trim().is_empty()
    {
        tags.push(q.trim());
    }
    if target.include_release_group
        && let Some(ref g) = payload.release_group
        && !g.trim().is_empty()
    {
        tags.push(g.trim());
    }
    if !tags.is_empty() {
        segments.push(format!("[{}]", tags.join(", ")));
    }
    if target.include_feed && !payload.feed.trim().is_empty() {
        segments.push(format!("(feed: {})", payload.feed.trim()));
    }
    if segments.is_empty() {
        format_title_for(target, payload)
    } else {
        segments.join(" ")
    }
}

/// Replace `{placeholder}` tokens using `payload`, respecting `target`'s `include_*` flags.
fn replace_placeholders(
    template: &str,
    payload: &EpisodeNotification,
    target: &NotificationTarget,
) -> String {
    let show = if target.include_show {
        payload.show.as_str()
    } else {
        ""
    };
    let episode_marker = if target.include_episode {
        payload.episode_marker.as_deref().unwrap_or("")
    } else {
        ""
    };
    let season_str = if target.include_episode {
        payload.season.map(|n| n.to_string()).unwrap_or_default()
    } else {
        String::new()
    };
    let episode_num_str = if target.include_episode {
        payload.episode.map(|n| n.to_string()).unwrap_or_default()
    } else {
        String::new()
    };
    let quality = if target.include_quality {
        payload.quality.as_deref().unwrap_or("")
    } else {
        ""
    };
    let group = if target.include_release_group {
        payload.release_group.as_deref().unwrap_or("")
    } else {
        ""
    };
    let title = if target.include_title {
        payload.title.as_str()
    } else {
        ""
    };
    let feed = if target.include_feed {
        payload.feed.as_str()
    } else {
        ""
    };
    let category = payload.category.as_deref().unwrap_or("");
    let torrent_id = payload
        .torrent_id
        .map(|n| n.to_string())
        .unwrap_or_default();

    template
        .replace("{show}", show)
        .replace("{episode}", episode_marker)
        .replace("{season}", &season_str)
        .replace("{episode_num}", &episode_num_str)
        .replace("{quality}", quality)
        .replace("{group}", group)
        .replace("{title}", title)
        .replace("{feed}", feed)
        .replace("{category}", category)
        .replace("{event}", &payload.event)
        .replace("{torrent_id}", &torrent_id)
}

fn render_text_template(
    template: &str,
    payload: &EpisodeNotification,
    target: &NotificationTarget,
) -> String {
    replace_placeholders(template, payload, target)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn replace_placeholders_in_json(
    value: &mut serde_json::Value,
    payload: &EpisodeNotification,
    target: &NotificationTarget,
) {
    match value {
        serde_json::Value::String(s) => {
            *s = replace_placeholders(s, payload, target);
        }
        serde_json::Value::Array(items) => {
            for item in items {
                replace_placeholders_in_json(item, payload, target);
            }
        }
        serde_json::Value::Object(map) => {
            for val in map.values_mut() {
                replace_placeholders_in_json(val, payload, target);
            }
        }
        _ => {}
    }
}

/// Build the JSON payload sent to a Webhook target.
///
/// Uses `target.webhook_body_template` when set (substituting `{placeholders}`
/// inside JSON string values so special characters are always safely escaped).
/// Otherwise emits the standard JSON object filtered to the enabled fields.
pub fn render_webhook_payload(
    target: &NotificationTarget,
    payload: &EpisodeNotification,
) -> anyhow::Result<serde_json::Value> {
    if let Some(ref tpl) = target.webhook_body_template {
        let trimmed = tpl.trim();
        if !trimmed.is_empty() {
            let mut value: serde_json::Value =
                serde_json::from_str(trimmed).context("invalid webhook JSON template")?;
            replace_placeholders_in_json(&mut value, payload, target);
            return Ok(value);
        }
    }

    let mut map = serde_json::Map::new();
    map.insert(
        "event".to_string(),
        serde_json::Value::String(payload.event.clone()),
    );
    if target.include_show {
        map.insert("show".to_string(), serde_json::json!(payload.show));
    }
    if target.include_episode {
        map.insert("season".to_string(), serde_json::json!(payload.season));
        map.insert("episode".to_string(), serde_json::json!(payload.episode));
        map.insert(
            "episode_marker".to_string(),
            serde_json::json!(payload.episode_marker),
        );
    }
    if target.include_title {
        map.insert("title".to_string(), serde_json::json!(payload.title));
    }
    if target.include_feed {
        map.insert("feed".to_string(), serde_json::json!(payload.feed));
    }
    if target.include_quality {
        map.insert("quality".to_string(), serde_json::json!(payload.quality));
    }
    if target.include_release_group {
        map.insert(
            "release_group".to_string(),
            serde_json::json!(payload.release_group),
        );
    }
    map.insert("category".to_string(), serde_json::json!(payload.category));
    map.insert(
        "torrent_id".to_string(),
        serde_json::json!(payload.torrent_id),
    );
    Ok(serde_json::Value::Object(map))
}

/// Validate a notification target's required fields before persisting.
pub fn validate_target(target: &NotificationTarget) -> anyhow::Result<()> {
    if target.name.trim().is_empty() {
        bail!("notification name must not be empty");
    }
    match target.kind {
        NotificationKind::Webhook => {
            let url = target
                .url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .context("webhook URL is required")?;
            validate_webhook_url(url)?;
            if let Some(ref tpl) = target.webhook_body_template {
                let trimmed = tpl.trim();
                if !trimmed.is_empty() {
                    serde_json::from_str::<serde_json::Value>(trimmed)
                        .context("webhook JSON template must be valid JSON")?;
                }
            }
        }
        NotificationKind::Pushover => {
            if target
                .pushover_user_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none()
            {
                bail!("Pushover user key is required");
            }
            if target
                .pushover_api_token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none()
            {
                bail!("Pushover API token is required");
            }
        }
        NotificationKind::Pushbullet => {
            if target
                .pushbullet_token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none()
            {
                bail!("Pushbullet access token is required");
            }
        }
    }
    Ok(())
}

/// Only allow `http://` and `https://` webhook endpoints.
pub fn validate_webhook_url(raw: &str) -> anyhow::Result<()> {
    let parsed = url::Url::parse(raw).context("invalid webhook URL")?;
    match parsed.scheme() {
        "http" | "https" => Ok(()),
        other => bail!("unsupported webhook URL scheme: {other}"),
    }
}

/// Fire-and-forget dispatch to all enabled targets so slow endpoints never block RSS polling.
pub fn dispatch_notifications(targets: Vec<NotificationTarget>, payload: EpisodeNotification) {
    let enabled: Vec<NotificationTarget> = targets.into_iter().filter(|t| t.enabled).collect();
    if enabled.is_empty() {
        return;
    }
    tokio::spawn(async move {
        let client = match reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(NOTIFY_TIMEOUT)
            .build()
        {
            Ok(c) => c,
            Err(e) => {
                warn!(error = %e, "failed to create RSS notification HTTP client");
                return;
            }
        };
        for target in &enabled {
            match send_notification(&client, target, &payload).await {
                Ok(()) => {
                    debug!(
                        target = %target.name,
                        kind = target.kind.as_str(),
                        show = %payload.show,
                        episode = ?payload.episode_marker,
                        "RSS notification delivered"
                    );
                }
                Err(e) => {
                    warn!(
                        target = %target.name,
                        kind = target.kind.as_str(),
                        error = %e,
                        "RSS notification failed"
                    );
                }
            }
        }
    });
}

/// Deliver one notification to a single target.
pub async fn send_notification(
    client: &reqwest::Client,
    target: &NotificationTarget,
    payload: &EpisodeNotification,
) -> anyhow::Result<()> {
    let title = format_title_for(target, payload);
    let body = format_body_for(target, payload);

    match target.kind {
        NotificationKind::Webhook => {
            let url = target
                .url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .context("missing webhook URL")?;
            validate_webhook_url(url)?;
            let webhook_body = render_webhook_payload(target, payload)?;
            let resp = crate::safe_fetch::post_json(url, &webhook_body, NOTIFY_TIMEOUT)
                .await
                .context("webhook request failed")?;
            if !resp.status().is_success() {
                bail!("webhook returned HTTP {}", resp.status());
            }
        }
        NotificationKind::Pushover => {
            let user = target
                .pushover_user_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .context("missing Pushover user key")?;
            let token = target
                .pushover_api_token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .context("missing Pushover API token")?;
            let resp = client
                .post(PUSHOVER_API_URL)
                .timeout(NOTIFY_TIMEOUT)
                .json(&serde_json::json!({
                    "token": token,
                    "user": user,
                    "title": title,
                    "message": body,
                }))
                .send()
                .await
                .context("Pushover request failed")?;
            if !resp.status().is_success() {
                bail!("Pushover returned HTTP {}", resp.status());
            }
        }
        NotificationKind::Pushbullet => {
            let token = target
                .pushbullet_token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .context("missing Pushbullet access token")?;
            let resp = client
                .post(PUSHBULLET_API_URL)
                .timeout(NOTIFY_TIMEOUT)
                .header("Access-Token", token)
                .json(&serde_json::json!({
                    "type": "note",
                    "title": title,
                    "body": body,
                }))
                .send()
                .await
                .context("Pushbullet request failed")?;
            if !resp.status().is_success() {
                bail!("Pushbullet returned HTTP {}", resp.status());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_target(kind: NotificationKind) -> NotificationTarget {
        NotificationTarget {
            id: "n1".to_string(),
            name: "Test".to_string(),
            kind,
            enabled: true,
            url: None,
            pushover_user_key: None,
            pushover_api_token: None,
            pushbullet_token: None,
            include_show: true,
            include_episode: true,
            include_quality: true,
            include_release_group: true,
            include_title: true,
            include_feed: true,
            title_template: None,
            message_template: None,
            webhook_body_template: None,
        }
    }

    fn sample_payload() -> EpisodeNotification {
        EpisodeNotification::for_episode(EpisodeNotificationEvent {
            show: "Example Show".to_string(),
            season: Some(2),
            episode: Some(5),
            title: "Example.Show.S02E05.1080p-GRP.mkv".to_string(),
            feed: "tv".to_string(),
            quality: Some("1080p".to_string()),
            release_group: Some("GRP".to_string()),
            category: Some("tv".to_string()),
            torrent_id: Some(7),
        })
    }

    #[test]
    fn formats_title_and_body_with_show_and_episode() {
        let payload = sample_payload();
        assert_eq!(payload.event, "episode_added");
        assert_eq!(payload.episode_marker.as_deref(), Some("S02E05"));
        assert_eq!(payload.format_title(), "Example Show S02E05");
        assert_eq!(
            payload.format_body(),
            "Example.Show.S02E05.1080p-GRP.mkv [1080p, GRP] (feed: tv)"
        );
    }

    #[test]
    fn respects_include_toggles_and_custom_templates() {
        let payload = sample_payload();
        let mut target = base_target(NotificationKind::Pushover);
        target.include_feed = false;
        target.include_release_group = false;

        assert_eq!(format_title_for(&target, &payload), "Example Show S02E05");
        assert_eq!(
            format_body_for(&target, &payload),
            "Example.Show.S02E05.1080p-GRP.mkv [1080p]"
        );

        target.title_template = Some("New: {show} ({episode})".to_string());
        target.message_template = Some("{quality} from {feed}".to_string());
        assert_eq!(
            format_title_for(&target, &payload),
            "New: Example Show (S02E05)"
        );
        // `include_feed` is false so `{feed}` expands to empty string.
        assert_eq!(format_body_for(&target, &payload), "1080p from");
    }

    #[test]
    fn renders_filtered_and_custom_webhook_json() {
        let payload = sample_payload();
        let mut target = base_target(NotificationKind::Webhook);
        target.url = Some("https://example.com/hook".to_string());
        target.include_title = false;
        target.include_release_group = false;

        let filtered = render_webhook_payload(&target, &payload).unwrap();
        assert!(filtered.get("show").is_some());
        assert!(filtered.get("episode_marker").is_some());
        assert!(filtered.get("quality").is_some());
        assert!(filtered.get("title").is_none());
        assert!(filtered.get("release_group").is_none());

        target.webhook_body_template =
            Some(r#"{"content":"{show} {episode} ({quality})"}"#.to_string());
        let custom = render_webhook_payload(&target, &payload).unwrap();
        assert_eq!(
            custom,
            serde_json::json!({ "content": "Example Show S02E05 (1080p)" })
        );
    }

    #[test]
    fn redacts_secrets_in_view() {
        let mut pushover = base_target(NotificationKind::Pushover);
        pushover.name = "Phone".to_string();
        pushover.pushover_user_key = Some("secret-user-key".to_string());
        pushover.pushover_api_token = Some("secret-token".to_string());
        let view = NotificationTargetView::from(&pushover);
        assert!(view.has_pushover_user_key);
        assert!(view.has_pushover_api_token);
        assert!(!view.has_pushbullet_token);
        assert!(!view.has_url);

        let mut webhook = base_target(NotificationKind::Webhook);
        webhook.id = "w1".to_string();
        webhook.name = "Hook".to_string();
        webhook.url = Some("https://user:pass@hooks.example.com/secret/path?token=xyz".to_string());
        let webhook_view = NotificationTargetView::from(&webhook);
        assert!(webhook_view.has_url);
        assert_eq!(
            webhook_view.url.as_deref(),
            Some("https://hooks.example.com/...")
        );
    }

    #[test]
    fn validates_targets_and_webhook_scheme() {
        let mut bad_webhook = base_target(NotificationKind::Webhook);
        bad_webhook.url = Some("file:///etc/passwd".to_string());
        assert!(validate_target(&bad_webhook).is_err());

        let mut good_webhook = base_target(NotificationKind::Webhook);
        good_webhook.url = Some("https://example.com/hook".to_string());
        assert!(validate_target(&good_webhook).is_ok());

        good_webhook.webhook_body_template = Some("{not json".to_string());
        assert!(validate_target(&good_webhook).is_err());

        let missing_pb = base_target(NotificationKind::Pushbullet);
        assert!(validate_target(&missing_pb).is_err());
    }
}
