//! Timestamp formats for RSS persistence, the RSS API and the qBittorrent
//! compat layer.
//!
//! These fields used to be `chrono::DateTime<Utc>`. The text shapes below are
//! the ones chrono produced, so stored `rss.db` rows and API payloads from
//! older builds still read, and rows and payloads written now are unchanged:
//!
//! * JSON / API: RFC 3339, `Z` suffix, 0, 3, 6 or 9 fractional digits.
//! * SQLite text columns: RFC 3339, `+00:00` suffix, same fraction rule.
//! * qBittorrent task times: RFC 2822, `+0000`.

use jiff::Timestamp;

fn fraction(ts: Timestamp) -> String {
    // jiff's subsec is negative before 1970 while strftime floors the seconds;
    // chrono keeps nanos in 0..1e9 with floored seconds, so normalise to that.
    let nanos = ts.subsec_nanosecond().rem_euclid(1_000_000_000);
    if nanos == 0 {
        String::new()
    } else if nanos % 1_000_000 == 0 {
        format!(".{:03}", nanos / 1_000_000)
    } else if nanos % 1_000 == 0 {
        format!(".{:06}", nanos / 1_000)
    } else {
        format!(".{nanos:09}")
    }
}

fn rfc3339(ts: Timestamp, suffix: &str) -> String {
    format!(
        "{}{}{suffix}",
        ts.strftime("%Y-%m-%dT%H:%M:%S"),
        fraction(ts)
    )
}

/// RFC 3339 with a `Z` suffix (the JSON shape).
pub(crate) fn to_rfc3339_z(ts: Timestamp) -> String {
    rfc3339(ts, "Z")
}

/// RFC 3339 with a `+00:00` suffix (the shape stored in SQLite).
pub(crate) fn to_rfc3339_offset(ts: Timestamp) -> String {
    rfc3339(ts, "+00:00")
}

/// RFC 2822 in UTC, e.g. `Wed, 9 Dec 2026 20:51:33 +0000`.
#[cfg(feature = "http-api")]
pub(crate) fn to_rfc2822(ts: Timestamp) -> String {
    ts.strftime("%a, %-d %b %Y %H:%M:%S +0000").to_string()
}

/// Parse an RFC 3339 timestamp with any offset.
pub(crate) fn parse_rfc3339(s: &str) -> Option<Timestamp> {
    s.parse().ok()
}

/// `#[serde(with = "crate::timestamp::serde_z")]` for `Timestamp`.
pub(crate) mod serde_z {
    use super::*;
    use serde::{Deserialize, Deserializer, Serializer, de::Error as _};

    pub fn serialize<S: Serializer>(ts: &Timestamp, ser: S) -> Result<S::Ok, S::Error> {
        ser.collect_str(&to_rfc3339_z(*ts))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(de: D) -> Result<Timestamp, D::Error> {
        let s = String::deserialize(de)?;
        s.parse().map_err(D::Error::custom)
    }
}

/// `#[serde(with = "crate::timestamp::serde_z_opt")]` for `Option<Timestamp>`.
pub(crate) mod serde_z_opt {
    use super::*;
    use serde::{Deserialize, Deserializer, Serializer, de::Error as _};

    pub fn serialize<S: Serializer>(ts: &Option<Timestamp>, ser: S) -> Result<S::Ok, S::Error> {
        match ts {
            Some(ts) => ser.collect_str(&to_rfc3339_z(*ts)),
            None => ser.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(de: D) -> Result<Option<Timestamp>, D::Error> {
        Option::<String>::deserialize(de)?
            .map(|s| s.parse().map_err(D::Error::custom))
            .transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::{Deserialize, Serialize};

    fn ts(secs: i64, nanos: i32) -> Timestamp {
        Timestamp::new(secs, nanos).unwrap()
    }

    #[derive(Serialize, Deserialize, PartialEq, Debug)]
    struct Shape {
        #[serde(with = "serde_z")]
        at: Timestamp,
        #[serde(default, with = "serde_z_opt")]
        maybe: Option<Timestamp>,
    }

    // Golden strings come from chrono 0.4 (`DateTime<Utc>` serde,
    // `to_rfc3339()` and `to_rfc2822()`), compared when this was written.
    const CASES: [(i64, i32, &str, &str); 5] = [
        (
            1_765_313_493,
            0,
            "2025-12-09T20:51:33Z",
            "2025-12-09T20:51:33+00:00",
        ),
        (
            1_765_313_493,
            500_000_000,
            "2025-12-09T20:51:33.500Z",
            "2025-12-09T20:51:33.500+00:00",
        ),
        (
            1_765_313_493,
            208_008_000,
            "2025-12-09T20:51:33.208008Z",
            "2025-12-09T20:51:33.208008+00:00",
        ),
        (
            1_765_313_493,
            208_008_123,
            "2025-12-09T20:51:33.208008123Z",
            "2025-12-09T20:51:33.208008123+00:00",
        ),
        (
            0,
            1,
            "1970-01-01T00:00:00.000000001Z",
            "1970-01-01T00:00:00.000000001+00:00",
        ),
    ];

    #[test]
    fn json_shape_matches_chrono() {
        for (secs, nanos, z, _) in CASES {
            let t = ts(secs, nanos);
            let json = serde_json::to_string(&Shape {
                at: t,
                maybe: Some(t),
            })
            .unwrap();
            assert_eq!(json, format!(r#"{{"at":"{z}","maybe":"{z}"}}"#));
            let back: Shape = serde_json::from_str(&json).unwrap();
            assert_eq!(back.at, t);
            assert_eq!(back.maybe, Some(t));
        }
        let none = serde_json::to_string(&Shape {
            at: ts(0, 0),
            maybe: None,
        })
        .unwrap();
        assert_eq!(none, r#"{"at":"1970-01-01T00:00:00Z","maybe":null}"#);
        let missing: Shape = serde_json::from_str(r#"{"at":"1970-01-01T00:00:00Z"}"#).unwrap();
        assert_eq!(missing.maybe, None);
    }

    #[test]
    fn sqlite_text_shape_matches_chrono() {
        for (secs, nanos, _, off) in CASES {
            let t = ts(secs, nanos);
            assert_eq!(to_rfc3339_offset(t), off);
            assert_eq!(parse_rfc3339(off), Some(t));
        }
    }

    #[test]
    fn parses_other_offsets_and_rejects_garbage() {
        assert_eq!(
            parse_rfc3339("2025-12-09T21:51:33+01:00"),
            Some(ts(1_765_313_493, 0))
        );
        assert_eq!(parse_rfc3339("not a date"), None);
    }

    #[cfg(feature = "http-api")]
    #[test]
    fn rfc2822_matches_chrono() {
        // chrono 0.4.45 does not zero-pad the day of month.
        assert_eq!(
            to_rfc2822(ts(1_765_313_493, 208_008_123)),
            "Tue, 9 Dec 2025 20:51:33 +0000"
        );
        assert_eq!(to_rfc2822(ts(0, 0)), "Thu, 1 Jan 1970 00:00:00 +0000");
        // Day 10 and later are two digits.
        assert_eq!(
            to_rfc2822(ts(1_765_399_893, 0)),
            "Wed, 10 Dec 2025 20:51:33 +0000"
        );
        assert_eq!(
            to_rfc2822(ts(1_767_225_599, 0)),
            "Wed, 31 Dec 2025 23:59:59 +0000"
        );
    }

    #[test]
    fn pre_epoch_fraction_matches_chrono() {
        // chrono keeps nanos in 0..1e9 and floors the seconds, so
        // (-1s, +5ns) is 23:59:59.000000005.
        let t = ts(-1, 5);
        assert_eq!(to_rfc3339_z(t), "1969-12-31T23:59:59.000000005Z");
        assert_eq!(to_rfc3339_offset(t), "1969-12-31T23:59:59.000000005+00:00");
        assert_eq!(parse_rfc3339(&to_rfc3339_offset(t)), Some(t));
        let t = ts(-1, 500_000_000);
        assert_eq!(to_rfc3339_z(t), "1969-12-31T23:59:59.500Z");
        let t = ts(-2, 208_008_000);
        assert_eq!(to_rfc3339_offset(t), "1969-12-31T23:59:58.208008+00:00");
        assert_eq!(to_rfc3339_z(ts(-1, 0)), "1969-12-31T23:59:59Z");
    }
}
