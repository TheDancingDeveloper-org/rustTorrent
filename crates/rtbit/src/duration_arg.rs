//! `--flag 30s` style duration parsing for CLI arguments and env vars.
//!
//! A std-only port of the `humantime` 2.x `parse_duration` grammar (MIT OR
//! Apache-2.0), which the CLI used before that crate was flagged unmaintained
//! (RUSTSEC-2026-0542). Accepted values are unchanged: `30s`, `1h 30m`,
//! `2s500ms`, `4.2s`, and a bare `0`.

use std::fmt;
use std::str::Chars;
use std::time::Duration;

#[derive(Debug, PartialEq, Clone)]
pub enum Error {
    InvalidCharacter(usize),
    NumberExpected(usize),
    UnknownUnit { unit: String, value: u64 },
    NumberOverflow,
    Empty,
}

impl std::error::Error for Error {}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::InvalidCharacter(offset) => write!(f, "invalid character at {offset}"),
            Error::NumberExpected(offset) => write!(f, "expected number at {offset}"),
            Error::UnknownUnit { unit, value } if unit.is_empty() => {
                write!(f, "time unit needed, for example {value}sec or {value}ms")
            }
            Error::UnknownUnit { unit, .. } => write!(
                f,
                "unknown time unit {unit:?}, supported units: ns, us/µs, ms, sec, min, hours, days, weeks, months, years (and few variations)"
            ),
            Error::NumberOverflow => write!(
                f,
                "number is too large or cannot be represented without a lack of precision (values below 1ns are not supported)"
            ),
            Error::Empty => write!(f, "value was empty"),
        }
    }
}

trait OverflowOp: Sized {
    fn mul(self, other: Self) -> Result<Self, Error>;
    fn add(self, other: Self) -> Result<Self, Error>;
    fn div(self, other: Self) -> Result<Self, Error>;
}

impl OverflowOp for u64 {
    fn mul(self, other: Self) -> Result<Self, Error> {
        self.checked_mul(other).ok_or(Error::NumberOverflow)
    }
    fn add(self, other: Self) -> Result<Self, Error> {
        self.checked_add(other).ok_or(Error::NumberOverflow)
    }
    fn div(self, other: Self) -> Result<Self, Error> {
        match self % other {
            0 => Ok(self / other),
            _ => Err(Error::NumberOverflow),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Fraction {
    numerator: u64,
    denominator: u64,
}

#[derive(Clone, Copy)]
enum Unit {
    Nanosecond,
    Microsecond,
    Millisecond,
    Second,
    Minute,
    Hour,
    Day,
    Week,
    Month,
    Year,
}

fn unit_from_str(s: &str) -> Option<Unit> {
    Some(match s {
        "nanos" | "nsec" | "ns" => Unit::Nanosecond,
        "usec" | "us" | "µs" => Unit::Microsecond,
        "millis" | "msec" | "ms" => Unit::Millisecond,
        "seconds" | "second" | "secs" | "sec" | "s" => Unit::Second,
        "minutes" | "minute" | "min" | "mins" | "m" => Unit::Minute,
        "hours" | "hour" | "hr" | "hrs" | "h" => Unit::Hour,
        "days" | "day" | "d" => Unit::Day,
        "weeks" | "week" | "wk" | "wks" | "w" => Unit::Week,
        "months" | "month" | "M" => Unit::Month,
        "years" | "year" | "yr" | "yrs" | "y" => Unit::Year,
        _ => return None,
    })
}

struct Parser<'a> {
    iter: Chars<'a>,
    src: &'a str,
}

impl Parser<'_> {
    fn parse(mut self) -> Result<Duration, Error> {
        let mut n = self.parse_first_char()?.ok_or(Error::Empty)?;
        let mut out = Duration::ZERO;
        'outer: loop {
            let mut frac = None;
            let mut off = self.off();
            while let Some(c) = self.iter.next() {
                match c {
                    '0'..='9' => {
                        n = n
                            .checked_mul(10)
                            .and_then(|x| x.checked_add(c as u64 - '0' as u64))
                            .ok_or(Error::NumberOverflow)?;
                    }
                    c if c.is_whitespace() => {}
                    'a'..='z' | 'A'..='Z' | 'µ' => {
                        break;
                    }
                    '.' => {
                        frac = Some(self.parse_fractional_part(&mut off)?);
                        break;
                    }
                    _ => {
                        return Err(Error::InvalidCharacter(off));
                    }
                }
                off = self.off();
            }
            let start = off;
            let mut off = self.off();
            while let Some(c) = self.iter.next() {
                match c {
                    '0'..='9' => {
                        self.parse_unit(n, frac, start, off, &mut out)?;
                        n = c as u64 - '0' as u64;
                        continue 'outer;
                    }
                    c if c.is_whitespace() => break,
                    'a'..='z' | 'A'..='Z' | 'µ' => {}
                    _ => {
                        return Err(Error::InvalidCharacter(off));
                    }
                }
                off = self.off();
            }

            self.parse_unit(n, frac, start, off, &mut out)?;
            n = match self.parse_first_char()? {
                Some(n) => n,
                None => return Ok(out),
            };
        }
    }

    fn parse_first_char(&mut self) -> Result<Option<u64>, Error> {
        let off = self.off();
        for c in self.iter.by_ref() {
            match c {
                '0'..='9' => return Ok(Some(c as u64 - '0' as u64)),
                c if c.is_whitespace() => continue,
                _ => return Err(Error::NumberExpected(off)),
            }
        }
        Ok(None)
    }

    fn parse_fractional_part(&mut self, off: &mut usize) -> Result<Fraction, Error> {
        let mut numerator = 0u64;
        let mut denominator = 1u64;
        let mut zeros = true;
        while let Some(c) = self.iter.next() {
            match c {
                '0' => {
                    denominator = denominator.checked_mul(10).ok_or(Error::NumberOverflow)?;
                    if !zeros {
                        numerator = numerator.checked_mul(10).ok_or(Error::NumberOverflow)?;
                    }
                }
                '1'..='9' => {
                    zeros = false;
                    denominator = denominator.checked_mul(10).ok_or(Error::NumberOverflow)?;
                    numerator = numerator
                        .checked_mul(10)
                        .and_then(|x| x.checked_add(c as u64 - '0' as u64))
                        .ok_or(Error::NumberOverflow)?;
                }
                c if c.is_whitespace() => {}
                'a'..='z' | 'A'..='Z' | 'µ' => {
                    break;
                }
                _ => return Err(Error::InvalidCharacter(*off)),
            };
            *off = self.off();
        }
        if denominator == 1 {
            return Err(Error::InvalidCharacter(*off));
        }
        Ok(Fraction {
            numerator,
            denominator,
        })
    }

    fn off(&self) -> usize {
        self.src.len() - self.iter.as_str().len()
    }

    fn parse_unit(
        &mut self,
        n: u64,
        frac: Option<Fraction>,
        start: usize,
        end: usize,
        out: &mut Duration,
    ) -> Result<(), Error> {
        let Some(unit) = unit_from_str(&self.src[start..end]) else {
            return Err(Error::UnknownUnit {
                unit: self.src[start..end].to_owned(),
                value: n,
            });
        };

        let (sec, nsec) = match unit {
            Unit::Nanosecond => (0u64, n),
            Unit::Microsecond => (0u64, n.mul(1000)?),
            Unit::Millisecond => (0u64, n.mul(1_000_000)?),
            Unit::Second => (n, 0),
            Unit::Minute => (n.mul(60)?, 0),
            Unit::Hour => (n.mul(3600)?, 0),
            Unit::Day => (n.mul(86400)?, 0),
            Unit::Week => (n.mul(86400 * 7)?, 0),
            Unit::Month => (n.mul(2_630_016)?, 0), // 30.44d
            Unit::Year => (n.mul(31_557_600)?, 0), // 365.25d
        };
        add_current(sec, nsec, out)?;

        if let Some(Fraction {
            numerator: n,
            denominator: d,
        }) = frac
        {
            let (sec, nsec) = match unit {
                Unit::Nanosecond => return Err(Error::NumberOverflow),
                Unit::Microsecond => (0, n.mul(1000)?.div(d)?),
                Unit::Millisecond => (0, n.mul(1_000_000)?.div(d)?),
                Unit::Second => (0, n.mul(1_000_000_000)?.div(d)?),
                Unit::Minute => (0, n.mul(60_000_000_000)?.div(d)?),
                Unit::Hour => (n.mul(3600)?.div(d)?, 0),
                Unit::Day => (n.mul(86400)?.div(d)?, 0),
                Unit::Week => (n.mul(86400 * 7)?.div(d)?, 0),
                Unit::Month => (n.mul(2_630_016)?.div(d)?, 0),
                Unit::Year => (n.mul(31_557_600)?.div(d)?, 0),
            };
            add_current(sec, nsec, out)?;
        }
        Ok(())
    }
}

fn add_current(mut sec: u64, nsec: u64, out: &mut Duration) -> Result<(), Error> {
    let mut nsec = (out.subsec_nanos() as u64).add(nsec)?;
    if nsec > 1_000_000_000 {
        sec = sec.add(nsec / 1_000_000_000)?;
        nsec %= 1_000_000_000;
    }
    sec = out.as_secs().add(sec)?;
    *out = Duration::new(sec, nsec as u32);
    Ok(())
}

/// Parse a duration such as `1hour 12min 5s`, `250ms` or `4.2s`.
pub fn parse_duration(s: &str) -> Result<Duration, Error> {
    if s == "0" {
        return Ok(Duration::ZERO);
    }
    Parser {
        iter: s.chars(),
        src: s,
    }
    .parse()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_humantime_on_documented_inputs() {
        let s = Duration::from_secs;
        let cases: &[(&str, Duration)] = &[
            ("2s", s(2)),
            ("10s", s(10)),
            ("30m", s(1800)),
            ("1h 30m", s(5400)),
            ("1h30m", s(5400)),
            ("2s500ms", Duration::from_millis(2500)),
            ("100ms", Duration::from_millis(100)),
            ("1 day", s(86_400)),
            ("2 weeks", s(14 * 86_400)),
            ("1month", s(2_630_016)),
            ("1y", s(31_557_600)),
            ("5 µs", Duration::from_micros(5)),
            ("7ns", Duration::from_nanos(7)),
            ("  15 min  ", s(900)),
            ("0s", Duration::ZERO),
            ("0", Duration::ZERO),
            ("4.2s", Duration::from_millis(4200)),
            ("1.5h", s(5400)),
            ("1 0s", s(10)),
        ];
        for (input, want) in cases {
            assert_eq!(
                parse_duration(input).as_ref().ok(),
                Some(want),
                "input {input:?}"
            );
        }
    }

    #[test]
    fn rejects_what_humantime_rejected() {
        for bad in [
            "",
            "   ",
            "s",
            "10",
            "1.",
            "0 ",
            "-1s",
            "5 parsecs",
            "1h x",
            "10 ,s",
            "0.5ns",
            "1.0000000001s",
            "18446744073709551616s",
        ] {
            assert!(parse_duration(bad).is_err(), "input {bad:?}");
        }
    }
}
