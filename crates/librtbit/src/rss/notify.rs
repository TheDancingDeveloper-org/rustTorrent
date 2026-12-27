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
}

fn default_true() -> bool {
    true
}

/// Redacted view returned by `GET /rss/notifications` so tokens are not exposed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationTargetView {
    pub id: String,
    pub name: String,
    pub kind: NotificationKind,
    pub enabled: bool,
    pub url: Option<String>,
    pub pushover_user_key: Option<String>,
    pub has_pushover_api_token: bool,
    pub has_pushbullet_token: bool,
}

impl From<&NotificationTarget> for NotificationTargetView {
    fn from(t: &NotificationTarget) -> Self {
        Self {
            id: t.id.clone(),
            name: t.name.clone(),
            kind: t.kind,
            enabled: t.enabled,
            url: t.url.clone(),
            pushover_user_key: t.pushover_user_key.clone(),
            has_pushover_api_token: t
                .pushover_api_token
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            has_pushbullet_token: t
                .pushbullet_token
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
        }
    }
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
    pub fn for_episode(
        show: String,
        season: Option<u32>,
        episode: Option<u32>,
        title: String,
        feed: String,
        quality: Option<String>,
        release_group: Option<String>,
        category: Option<String>,
        torrent_id: Option<usize>,
    ) -> Self {
        let episode_marker = match (season, episode) {
            (Some(s), Some(e)) => Some(format!("S{s:02}E{e:02}")),
            _ => None,
        };
        Self {
            event: "episode_downloaded".to_string(),
            show,
            season,
            episode,
            episode_marker,
            title,
            feed,
            quality,
            release_group,
            category,
            torrent_id,
        }
    }

    pub fn test_sample() -> Self {
        Self::for_episode(
            "Example Show".to_string(),
            Some(1),
            Some(1),
            "Example.Show.S01E01.1080p.WEB-DL-GRP.mkv".to_string(),
            "test".to_string(),
            Some("1080p".to_string()),
            Some("GRP".to_string()),
            Some("tv".to_string()),
            None,
        )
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
        let client = match reqwest::Client::builder().timeout(NOTIFY_TIMEOUT).build() {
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
    let title = payload.format_title();
    let body = payload.format_body();

    match target.kind {
        NotificationKind::Webhook => {
            let url = target
                .url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .context("missing webhook URL")?;
            validate_webhook_url(url)?;
            let resp = client
                .post(url)
                .timeout(NOTIFY_TIMEOUT)
                .json(payload)
                .send()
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
                .form(&[
                    ("token", token),
                    ("user", user),
                    ("title", title.as_str()),
                    ("message", body.as_str()),
                ])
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

    #[test]
    fn formats_title_and_body_with_show_and_episode() {
        let payload = EpisodeNotification::for_episode(
            "Example Show".to_string(),
            Some(2),
            Some(5),
            "Example.Show.S02E05.1080p-GRP.mkv".to_string(),
            "tv".to_string(),
            Some("1080p".to_string()),
            Some("GRP".to_string()),
            Some("tv".to_string()),
            Some(7),
        );
        assert_eq!(payload.episode_marker.as_deref(), Some("S02E05"));
        assert_eq!(payload.format_title(), "Example Show S02E05");
        assert_eq!(
            payload.format_body(),
            "Example.Show.S02E05.1080p-GRP.mkv [1080p, GRP] (feed: tv)"
        );
    }

    #[test]
    fn redacts_tokens_in_view() {
        let target = NotificationTarget {
            id: "n1".to_string(),
            name: "Phone".to_string(),
            kind: NotificationKind::Pushover,
            enabled: true,
            url: None,
            pushover_user_key: Some("user-key".to_string()),
            pushover_api_token: Some("secret-token".to_string()),
            pushbullet_token: None,
        };
        let view = NotificationTargetView::from(&target);
        assert!(view.has_pushover_api_token);
        assert!(!view.has_pushbullet_token);
        assert_eq!(view.pushover_user_key.as_deref(), Some("user-key"));
    }

    #[test]
    fn validates_targets_and_webhook_scheme() {
        let bad_webhook = NotificationTarget {
            id: "w1".to_string(),
            name: "Bad".to_string(),
            kind: NotificationKind::Webhook,
            enabled: true,
            url: Some("file:///etc/passwd".to_string()),
            pushover_user_key: None,
            pushover_api_token: None,
            pushbullet_token: None,
        };
        assert!(validate_target(&bad_webhook).is_err());

        let good_webhook = NotificationTarget {
            url: Some("https://example.com/hook".to_string()),
            ..bad_webhook
        };
        assert!(validate_target(&good_webhook).is_ok());

        let missing_pb = NotificationTarget {
            id: "p1".to_string(),
            name: "PB".to_string(),
            kind: NotificationKind::Pushbullet,
            enabled: true,
            url: None,
            pushover_user_key: None,
            pushover_api_token: None,
            pushbullet_token: None,
        };
        assert!(validate_target(&missing_pb).is_err());
    }
}
