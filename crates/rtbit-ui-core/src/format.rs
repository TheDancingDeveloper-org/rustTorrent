//! Sizes, speeds and state labels for the torrent grid.

use rtbit_client::{Speed, TorrentState};

/// Bytes as a short binary size. `0 B` for nothing.
#[must_use]
pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{n} {}", UNITS[0])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// A daemon speed (`mbps`, mebibytes per second) as `12.3 KiB/s`.
#[must_use]
pub fn speed(speed: &Speed) -> String {
    let bytes_per_sec = speed.mbps * 1024.0 * 1024.0;
    if bytes_per_sec < 1.0 {
        return "0 B/s".to_owned();
    }
    format!("{}/s", bytes(bytes_per_sec as u64))
}

/// The daemon's own state word, or an em dash when the row has no stats.
#[must_use]
pub fn state_label(state: Option<TorrentState>) -> String {
    state.map_or_else(|| "—".to_owned(), |state| state.label().to_owned())
}

/// Prefix of the daemon's error for a stopped torrent whose payload is
/// missing or short; the rest names the first missing path.
pub const MISSING_FILES_ERROR: &str = "payload is missing or incomplete";

/// Whether the daemon flagged this torrent's payload as missing.
#[must_use]
pub fn is_missing_files(stats: Option<&rtbit_client::TorrentStats>) -> bool {
    stats
        .and_then(|stats| stats.error.as_deref())
        .is_some_and(|error| error.starts_with(MISSING_FILES_ERROR))
}

/// The state word for a row: "Files missing" when the payload is missing,
/// otherwise [`state_label`].
#[must_use]
pub fn row_state_label(stats: Option<&rtbit_client::TorrentStats>) -> String {
    if is_missing_files(stats) {
        "Files missing".to_owned()
    } else if let Some(moving) = stats.and_then(|s| s.moving.as_ref()) {
        match (moving.moved_bytes.min(moving.total_bytes) * 100).checked_div(moving.total_bytes) {
            Some(pct) => format!("Moving {pct}%"),
            None => "Moving".to_owned(),
        }
    } else if let Some(stats) = stats.filter(|s| s.state == Some(TorrentState::Initializing)) {
        if stats.queued_for_init == Some(true) {
            "Queued for check".to_owned()
        } else if let Some(pct) =
            (stats.progress_bytes.min(stats.total_bytes) * 100).checked_div(stats.total_bytes)
        {
            format!("Checking {pct}%")
        } else {
            "Checking".to_owned()
        }
    } else {
        state_label(stats.and_then(|stats| stats.state))
    }
}

/// `progress / total`, or just the size when the total is unknown.
#[must_use]
pub fn progress(done: u64, total: u64) -> String {
    if total == 0 {
        bytes(done)
    } else {
        format!("{} / {}", bytes(done), bytes(total))
    }
}

/// Bytes-per-second as a human-friendly rate: `"1.2 MB/s"`, `"500 KB/s"`, or `"∞"` for `None`.
#[must_use]
pub fn rate_bps(bps: Option<u32>) -> String {
    let Some(bps) = bps else {
        return "∞".to_owned();
    };
    if bps == 0 {
        return "0 B/s".to_owned();
    }
    format!("{}/s", bytes(u64::from(bps)))
}

/// Minutes since midnight → `"HH:MM"`.
#[must_use]
pub fn minutes_to_hhmm(minutes: u32) -> String {
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

/// `"HH:MM"` → minutes since midnight. `None` on bad format.
#[must_use]
pub fn hhmm_to_minutes(text: &str) -> Option<u32> {
    let text = text.trim();
    let (h, m) = text.split_once(':')?;
    let h: u32 = h.trim().parse().ok()?;
    let m: u32 = m.trim().parse().ok()?;
    if h >= 24 || m >= 60 {
        return None;
    }
    Some(h * 60 + m)
}

/// Day-bitmask (bit 0 = Monday … bit 6 = Sunday) → list of day abbreviations.
pub const DAY_LABELS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_speeds() {
        assert_eq!(bytes(0), "0 B");
        assert_eq!(bytes(1536), "1.5 KiB");
        assert_eq!(
            speed(&Speed {
                mbps: 0.0,
                human_readable: String::new()
            }),
            "0 B/s"
        );
        assert_eq!(state_label(Some(TorrentState::Live)), "live");
        assert_eq!(state_label(None), "—");
        let missing = rtbit_client::TorrentStats {
            state: Some(TorrentState::Paused),
            error: Some("payload is missing or incomplete on read-only storage: a/b.bin".into()),
            ..Default::default()
        };
        assert_eq!(row_state_label(Some(&missing)), "Files missing");
        assert_eq!(row_state_label(None), "—");
        let mut checking = rtbit_client::TorrentStats {
            state: Some(TorrentState::Initializing),
            progress_bytes: 42,
            total_bytes: 100,
            queued_for_init: Some(false),
            ..Default::default()
        };
        assert_eq!(row_state_label(Some(&checking)), "Checking 42%");
        checking.queued_for_init = Some(true);
        assert_eq!(row_state_label(Some(&checking)), "Queued for check");
        let moving = rtbit_client::TorrentStats {
            state: Some(TorrentState::Paused),
            moving: Some(rtbit_client::MoveProgress {
                destination: "/data".into(),
                total_bytes: 200,
                moved_bytes: 50,
            }),
            ..Default::default()
        };
        assert_eq!(row_state_label(Some(&moving)), "Moving 25%");
    }

    #[test]
    fn rate_bps_formatting() {
        assert_eq!(rate_bps(None), "∞");
        assert_eq!(rate_bps(Some(0)), "0 B/s");
        assert_eq!(rate_bps(Some(500)), "500 B/s");
        assert_eq!(rate_bps(Some(1_000_000)), "976.6 KiB/s");
        assert_eq!(rate_bps(Some(10_485_760)), "10.0 MiB/s");
    }

    #[test]
    fn hhmm_conversions() {
        assert_eq!(minutes_to_hhmm(0), "00:00");
        assert_eq!(minutes_to_hhmm(480), "08:00");
        assert_eq!(minutes_to_hhmm(1439), "23:59");
        assert_eq!(hhmm_to_minutes("08:00"), Some(480));
        assert_eq!(hhmm_to_minutes("23:59"), Some(1439));
        assert_eq!(hhmm_to_minutes("00:00"), Some(0));
        assert_eq!(hhmm_to_minutes("24:00"), None);
        assert_eq!(hhmm_to_minutes("12:60"), None);
        assert_eq!(hhmm_to_minutes("bad"), None);
    }
}
