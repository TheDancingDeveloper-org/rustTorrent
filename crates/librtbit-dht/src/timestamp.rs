//! Serde format for [`jiff::Timestamp`] fields in persisted DHT state.
//!
//! The on-disk shape is RFC 3339 in UTC with a `Z` suffix and 0, 3, 6 or 9
//! fractional digits (whichever is the shortest that is exact). That is the
//! shape the state file had when the field was a `chrono::DateTime<Utc>`, so
//! files written by older builds still load and files written now still load
//! in older builds.

use jiff::Timestamp;
use serde::{Deserialize, Deserializer, Serializer, de::Error as _};

/// RFC 3339 in UTC with `suffix` after the time (`Z` or `+00:00`) and 0, 3, 6
/// or 9 fractional digits (whichever is the shortest that is exact).
///
/// Shared with `librtbit`'s RSS timestamps so both persisted shapes stay in
/// step with what `chrono` produced.
pub fn format_rfc3339(ts: Timestamp, suffix: &str) -> String {
    let base = ts.strftime("%Y-%m-%dT%H:%M:%S");
    // Negative before 1970 in jiff; chrono keeps nanos in 0..1e9 with floored
    // seconds (which is what strftime prints), so normalise to match.
    let nanos = ts.subsec_nanosecond().rem_euclid(1_000_000_000);
    if nanos == 0 {
        format!("{base}{suffix}")
    } else if nanos % 1_000_000 == 0 {
        format!("{base}.{:03}{suffix}", nanos / 1_000_000)
    } else if nanos % 1_000 == 0 {
        format!("{base}.{:06}{suffix}", nanos / 1_000)
    } else {
        format!("{base}.{nanos:09}{suffix}")
    }
}

pub(crate) fn serialize<S: Serializer>(ts: &Timestamp, ser: S) -> Result<S::Ok, S::Error> {
    ser.collect_str(&format_rfc3339(*ts, "Z"))
}

pub(crate) fn deserialize<'de, D: Deserializer<'de>>(de: D) -> Result<Timestamp, D::Error> {
    let s = String::deserialize(de)?;
    s.parse::<Timestamp>().map_err(D::Error::custom)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::{Deserialize, Serialize};

    #[derive(Serialize, Deserialize, PartialEq, Debug)]
    struct Wrap {
        #[serde(with = "super")]
        time: Timestamp,
    }

    fn ts(secs: i64, nanos: i32) -> Timestamp {
        Timestamp::new(secs, nanos).unwrap()
    }

    /// Golden strings produced by `chrono::DateTime<Utc>`'s serde impl before
    /// the migration (verified against chrono 0.4 when this module was added).
    #[test]
    fn serializes_like_chrono_did() {
        let cases = [
            (ts(1_765_313_493, 0), "2025-12-09T20:51:33Z"),
            (ts(1_765_313_493, 500_000_000), "2025-12-09T20:51:33.500Z"),
            (
                ts(1_765_313_493, 208_008_000),
                "2025-12-09T20:51:33.208008Z",
            ),
            (
                ts(1_765_313_493, 208_008_123),
                "2025-12-09T20:51:33.208008123Z",
            ),
            (ts(1_765_313_493, 1), "2025-12-09T20:51:33.000000001Z"),
            (ts(0, 0), "1970-01-01T00:00:00Z"),
            // Pre-epoch: chrono floors the seconds and keeps nanos >= 0.
            (ts(-1, 5), "1969-12-31T23:59:59.000000005Z"),
            (ts(-1, 500_000_000), "1969-12-31T23:59:59.500Z"),
            (ts(-2, 208_008_000), "1969-12-31T23:59:58.208008Z"),
            (ts(-1, 0), "1969-12-31T23:59:59Z"),
        ];
        for (t, want) in cases {
            let json = serde_json::to_string(&Wrap { time: t }).unwrap();
            assert_eq!(json, format!(r#"{{"time":"{want}"}}"#));
            let back: Wrap = serde_json::from_str(&json).unwrap();
            assert_eq!(back.time, t);
        }
    }

    #[test]
    fn reads_offsets_and_lowercase_like_chrono_did() {
        let w: Wrap = serde_json::from_str(r#"{"time":"2025-12-09T21:51:33.5+01:00"}"#).unwrap();
        assert_eq!(w.time, ts(1_765_313_493, 500_000_000));
        let w: Wrap = serde_json::from_str(r#"{"time":"2025-12-09t20:51:33z"}"#).unwrap();
        assert_eq!(w.time, ts(1_765_313_493, 0));
        assert!(serde_json::from_str::<Wrap>(r#"{"time":"yesterday"}"#).is_err());
    }
}
