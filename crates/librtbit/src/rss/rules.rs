//! Per-feed download rules and smart-episode filters.
//!
//! Feed titles and the regexes stored against them come from untrusted input,
//! so every pattern is bounded before it is compiled and every match runs on
//! the `regex` crate, whose engine does not backtrack catastrophically.

use regex::Regex;

use super::models::{RssRule, RssSeries};

/// Longest pattern accepted from a feed rule or a feed filter.
pub const MAX_REGEX_BYTES: usize = 256;

/// Longest title a pattern is ever matched against.
const MAX_TITLE_BYTES: usize = 1024;

/// Wall-clock budget for one match. The linear engine finishes well inside
/// this; the cap is what a caller can rely on.
const MATCH_BUDGET: std::time::Duration = std::time::Duration::from_millis(50);

/// Why a pattern was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatternError {
    Empty,
    TooLong { bytes: usize },
    Invalid(String),
}

impl std::fmt::Display for PatternError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PatternError::Empty => write!(f, "regex must not be empty"),
            PatternError::TooLong { bytes } => {
                write!(f, "regex is {bytes} bytes; the limit is {MAX_REGEX_BYTES}")
            }
            PatternError::Invalid(msg) => write!(f, "invalid regex: {msg}"),
        }
    }
}

/// The regex crate's syntax errors span several lines (pattern, caret, reason).
/// Keep the reason only, so an API client can show it as one sentence.
fn one_line(err: &regex::Error) -> String {
    let text = err.to_string();
    let last = text.lines().map(str::trim).rfind(|line| !line.is_empty());
    let reason = last.unwrap_or("");
    reason.trim_prefix("error: ").to_owned()
}

/// A pattern that has passed the size and compile checks.
#[derive(Debug, Clone)]
pub struct BoundedPattern {
    source: String,
    compiled: Regex,
}

impl BoundedPattern {
    /// Compile `source`, refusing empty, oversized or invalid patterns.
    pub fn compile(source: &str) -> Result<Self, PatternError> {
        let source = source.trim();
        if source.is_empty() {
            return Err(PatternError::Empty);
        }
        let bytes = source.len();
        if bytes > MAX_REGEX_BYTES {
            return Err(PatternError::TooLong { bytes });
        }
        let compiled = Regex::new(source).map_err(|e| PatternError::Invalid(one_line(&e)))?;
        Ok(Self {
            source: source.to_string(),
            compiled,
        })
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    /// Whether `title` matches, inside the evaluation budget.
    ///
    /// A title longer than [`MAX_TITLE_BYTES`] is truncated before matching, and
    /// a match that would run past the budget is reported as no match, so a
    /// hostile title cannot stall the monitor.
    pub fn is_match(&self, title: &str) -> bool {
        let title = truncate_bytes(title, MAX_TITLE_BYTES);
        let started = std::time::Instant::now();
        let found = self.compiled.is_match(title);
        started.elapsed() <= MATCH_BUDGET && found
    }
}

fn truncate_bytes(value: &str, max: usize) -> &str {
    if value.len() <= max {
        return value;
    }
    let mut end = max;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

/// A season/episode seen in a title, such as `S02E05` or `2x05`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Episode {
    pub season: u32,
    pub episode: u32,
}

/// Episodes already downloaded for one series, so a rule does not fetch the
/// same episode twice and can require "newer than the last one".
#[derive(Debug, Clone, Default)]
pub struct EpisodeTracker {
    seen: std::collections::BTreeMap<String, Vec<Episode>>,
}

impl EpisodeTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record an episode as downloaded. Returns whether it was new.
    pub fn record(&mut self, series: &str, episode: Episode) -> bool {
        let key = normalize_series(series);
        if key.is_empty() {
            return false;
        }
        let episodes = self.seen.entry(key).or_default();
        if episodes.contains(&episode) {
            return false;
        }
        episodes.push(episode);
        true
    }

    pub fn contains(&self, series: &str, episode: Episode) -> bool {
        let key = normalize_series(series);
        if key.is_empty() {
            return false;
        }
        self.seen
            .get(&key)
            .is_some_and(|episodes| episodes.contains(&episode))
    }

    /// The latest episode recorded for a series, if any.
    pub fn latest(&self, series: &str) -> Option<Episode> {
        let key = normalize_series(series);
        if key.is_empty() {
            return None;
        }
        self.seen
            .get(&key)
            .and_then(|episodes| episodes.iter().copied().max())
    }
}

/// The form series names are compared and stored in: lowercase words of letters
/// and digits in any script, joined by single spaces. Empty when `series` has
/// no letter or digit, which means it can never match a title.
pub fn normalize_series(series: &str) -> String {
    let cleaned: String = series
        .to_lowercase()
        .chars()
        .filter(|c| !matches!(c, '\'' | '\u{2019}'))
        .collect();
    cleaned
        .split(|c: char| !c.is_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Pull a season and episode out of a title.
///
/// Accepts `S02E05`, `s2e5`, `2x05`, `EP22`, `E08`, and anime release markers
/// such as `Show - 47 (1080p)`, `Show - 12v2 (1080p)`, and `Show S2 - 12`.
/// Dates (`Show - 2026.12.21`), versions (`Distro - 24.04`), years and single
/// digit `E3` names are not episodes.
pub fn parse_episode(title: &str) -> Option<Episode> {
    let lower = title.to_ascii_lowercase();
    find_episode_span(&lower).map(|(_, episode)| episode)
}

fn find_episode_span(lower: &str) -> Option<(usize, Episode)> {
    if let Some(found) = find_tagged(lower) {
        return Some(found);
    }
    if let Some(found) = find_crossed(lower) {
        return Some(found);
    }
    if let Some(found) = find_anime_dashed(lower) {
        return Some(found);
    }
    find_ep_prefix(lower)
}

fn find_ep_prefix(lower: &str) -> Option<(usize, Episode)> {
    let bytes = lower.as_bytes();
    let mut index = 0;
    while index + 2 < bytes.len() {
        let at_boundary = index == 0 || !bytes[index - 1].is_ascii_alphanumeric();
        if bytes[index] == b'e' && at_boundary {
            let has_p = bytes.get(index + 1) == Some(&b'p');
            let num_start = if has_p {
                if bytes.get(index + 2) == Some(&b' ') {
                    index + 3
                } else {
                    index + 2
                }
            } else {
                index + 1
            };
            if let Some((episode, after_ep)) = read_number(lower, num_start)
                && episode > 0
                && !is_year(episode)
                // A lone `E` needs two digits, so the trade show E3 is not one.
                && (has_p || after_ep - num_start >= 2)
                && is_episode_end(bytes, after_ep)
            {
                return Some((index, Episode { season: 1, episode }));
            }
        }
        index += 1;
    }
    None
}

fn find_anime_dashed(lower: &str) -> Option<(usize, Episode)> {
    let bytes = lower.as_bytes();
    let mut search_from = 0;
    while let Some(rel) = lower[search_from..].find(" - ") {
        let dash_start = search_from + rel;
        let num_start = dash_start + 3;
        if let Some((episode, after_ep)) = read_number(lower, num_start)
            && episode > 0
            && !is_year(episode)
        {
            let mut end = after_ep;
            // Allow revision tags such as `12v2` or `11v3`.
            if bytes.get(end) == Some(&b'v')
                && let Some((_, after_rev)) = read_number(lower, end + 1)
            {
                end = after_rev;
            }
            if is_anime_episode_end(bytes, end)
                && !continues_as_number(bytes, end)
                && !continues_as_date(&lower[end..])
            {
                let (marker_start, season) = detect_trailing_season(lower, dash_start);
                return Some((marker_start, Episode { season, episode }));
            }
        }
        search_from = num_start;
    }
    None
}

/// If the text immediately before ` - ` ends with a standalone season marker
/// such as ` S2` or ` S02`, return the start index of that token and the season.
fn detect_trailing_season(lower: &str, dash_start: usize) -> (usize, u32) {
    let before = &lower[..dash_start];
    let trimmed = before.trim_end();
    let bytes = trimmed.as_bytes();
    let mut digit_start = trimmed.len();
    while digit_start > 0 && bytes[digit_start - 1].is_ascii_digit() {
        digit_start -= 1;
    }
    if digit_start < trimmed.len()
        && digit_start > 0
        && bytes[digit_start - 1] == b's'
        && (digit_start == 1 || !bytes[digit_start - 2].is_ascii_alphanumeric())
        && let Ok(season) = trimmed[digit_start..].parse::<u32>()
        && season > 0
    {
        return (digit_start - 1, season);
    }
    (dash_start, 1)
}

fn is_episode_end(bytes: &[u8], pos: usize) -> bool {
    match bytes.get(pos) {
        None => true,
        Some(b) => !b.is_ascii_alphanumeric() && *b != b'-',
    }
}

fn is_anime_episode_end(bytes: &[u8], pos: usize) -> bool {
    matches!(
        bytes.get(pos),
        None | Some(b' ' | b'(' | b'[' | b'.' | b'_')
    )
}

/// Whether an unmarked number is far more likely a year than an episode.
fn is_year(number: u32) -> bool {
    (1900..2100).contains(&number)
}

/// Whether the number ending at `pos` goes on as `.04` or `_12`, which makes it
/// a version or a date. A resolution (`Show - 05.1080p`) does not count.
fn continues_as_number(bytes: &[u8], pos: usize) -> bool {
    if !matches!(bytes.get(pos), Some(b'.' | b'_')) {
        return false;
    }
    let rest = &bytes[pos + 1..];
    let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
    digits > 0 && !(digits >= 3 && matches!(rest.get(digits), Some(b'p' | b'i')))
}

/// Whether the text after a number reads as the rest of a date: `21 dec 2026`
/// or `21 12 2026`.
fn continues_as_date(rest: &str) -> bool {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let mut words = rest.split([' ', '.', '_']).filter(|w| !w.is_empty());
    words.next().is_some_and(|word| {
        let numeric = word.len() <= 2 && word.bytes().all(|b| b.is_ascii_digit());
        numeric || MONTHS.iter().any(|month| word.starts_with(month))
    }) && words
        .next()
        .and_then(|word| read_number(word, 0))
        .is_some_and(|(year, _)| is_year(year))
}

fn read_number(text: &str, start: usize) -> Option<(u32, usize)> {
    let bytes = text.as_bytes();
    if start >= bytes.len() {
        return None;
    }
    let mut end = start;
    while end < bytes.len() && bytes[end].is_ascii_digit() && end - start < 4 {
        end += 1;
    }
    if end == start {
        return None;
    }
    let value: u32 = text[start..end].parse().ok()?;
    Some((value, end))
}

/// What a per-feed rule decided about one item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleDecision {
    /// Download it, under this category, for the rule with this id.
    Download {
        category: Option<String>,
        rule_id: String,
        track_episodes: bool,
    },
    /// No enabled rule matched.
    Skip,
}

/// Decide whether `title` should be downloaded under the rules for one feed.
///
/// A rule matches when its pattern matches the title and, if the rule tracks
/// episodes and the title carries one, that episode has not already been
/// recorded for the series. The first matching rule wins, in the order given.
pub fn decide(rules: &[RssRule], title: &str, tracker: &EpisodeTracker) -> RuleDecision {
    let episode = parse_episode(title);
    for rule in rules.iter().filter(|rule| rule.enabled) {
        let Ok(pattern) = BoundedPattern::compile(&rule.match_regex) else {
            continue;
        };
        if !pattern.is_match(title) {
            continue;
        }
        if let Some(episode) = episode.filter(|_| rule.track_episodes) {
            let series = series_key(title);
            if tracker.contains(&series, episode) {
                return RuleDecision::Skip;
            }
        }
        return RuleDecision::Download {
            category: rule.category.clone(),
            rule_id: rule.id.clone(),
            track_episodes: rule.track_episodes,
        };
    }
    RuleDecision::Skip
}

/// Strip one or more leading `[Tag]` prefixes (e.g. `[Group] `).
fn strip_leading_brackets(mut s: &str) -> &str {
    loop {
        let trimmed = s.trim_start();
        if let Some(rest) = trimmed.strip_prefix('[')
            && let Some(end) = rest.find(']')
        {
            s = &rest[end + 1..];
        } else {
            return trimmed;
        }
    }
}

/// The series a title belongs to: everything after leading `[Group]` tags and
/// before the episode marker, or the whole title when there is no marker.
pub fn series_key(title: &str) -> String {
    let lower = strip_leading_brackets(title).to_ascii_lowercase();
    let end = find_episode_span(&lower).map_or(lower.len(), |(marker, _)| marker);
    normalize_series(&lower[..end])
}

/// The key a row stored by an older release belongs under, when its stored key
/// still holds the episode marker (`show name s01e02 1080p` for a dot-separated
/// title). `None` means the stored key has no marker of this very episode: it is
/// already a series name, or was cut short in a way that cannot be undone.
pub(crate) fn rekey_stored_series(stored: &str, episode: Episode) -> Option<String> {
    let (marker, found) = find_tagged(stored)?;
    let key = normalize_series(&stored[..marker]);
    (found == episode && !key.is_empty()).then_some(key)
}

fn find_tagged(lower: &str) -> Option<(usize, Episode)> {
    let bytes = lower.as_bytes();
    let mut index = 0;
    while index + 3 < bytes.len() {
        let at_boundary = index == 0 || !bytes[index - 1].is_ascii_alphanumeric();
        if bytes[index] == b's'
            && at_boundary
            && let Some((season, mut after_season)) = read_number(lower, index + 1)
        {
            while matches!(bytes.get(after_season), Some(b' ' | b'.' | b'_')) {
                after_season += 1;
            }
            if bytes.get(after_season) == Some(&b'e')
                && let Some((episode, _)) = read_number(lower, after_season + 1)
                && season > 0
                && episode > 0
            {
                return Some((index, Episode { season, episode }));
            }
        }
        index += 1;
    }
    None
}

fn find_crossed(lower: &str) -> Option<(usize, Episode)> {
    let bytes = lower.as_bytes();
    let mut index = 0;
    while index + 2 < bytes.len() {
        let at_boundary = index == 0 || !bytes[index - 1].is_ascii_alphanumeric();
        if bytes[index].is_ascii_digit()
            && at_boundary
            && let Some((season, after_season)) = read_number(lower, index)
            && bytes.get(after_season) == Some(&b'x')
            && bytes.get(after_season + 1).is_some_and(u8::is_ascii_digit)
            && let Some((episode, _)) = read_number(lower, after_season + 1)
            && season > 0
            && season < 100
            && episode > 0
        {
            return Some((index, Episode { season, episode }));
        }
        index += 1;
    }
    None
}

/// Decision returned when checking tracked series against a feed item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesMatch {
    pub series_id: String,
    pub category: Option<String>,
    pub destination_path: Option<String>,
}

/// Resolve a series destination path for a show and parsed episode.
///
/// Empty or whitespace-only paths return `None`. When provided, `{show}`
/// expands to the show name with `/`, `\`, and `..` replaced by spaces (and
/// whitespace collapsed) so a show name cannot traverse outside the
/// operator-configured destination template. If nothing safe remains after
/// sanitizing (e.g. `.` or `..`), `{show}` is left as-is. When an episode is
/// present, `{season}` expands to the season number (e.g. `1`) and
/// `{season_padded}` / `{season:02}` expand to a zero-padded two-digit season
/// (e.g. `01`).
pub fn resolve_series_destination(
    destination_path: Option<&str>,
    show: Option<&str>,
    episode: Option<Episode>,
) -> Option<String> {
    let trimmed = destination_path?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut resolved = trimmed.to_string();
    if let Some(show_name) = show.map(str::trim).filter(|s| !s.is_empty()) {
        let safe_show = show_name
            .replace(['/', '\\'], " ")
            .replace("..", " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if !safe_show.is_empty() && safe_show != "." {
            resolved = resolved.replace("{show}", &safe_show);
        }
    }
    if let Some(ep) = episode {
        let season = ep.season.to_string();
        let season_padded = format!("{:02}", ep.season);
        resolved = resolved
            .replace("{season_padded}", &season_padded)
            .replace("{season:02}", &season_padded)
            .replace("{season}", &season);
    }
    Some(resolved)
}

/// Check whether `title` contains `quality` (case-insensitive) with
/// separators normalized (so `WEB-DL` matches `WEB.DL` and `WEB DL`) on
/// non-alphanumeric token boundaries.
pub fn matches_quality(title: &str, quality: &str) -> bool {
    let want = normalize_series(quality);
    if want.is_empty() {
        return true;
    }
    let hay = normalize_series(title);
    let hay_tokens: Vec<&str> = hay.split_whitespace().collect();
    let want_tokens: Vec<&str> = want.split_whitespace().collect();
    hay_tokens
        .windows(want_tokens.len())
        .any(|window| window == want_tokens.as_slice())
}

/// Extract a release group tag from a release title, if present.
///
/// Supports trailing `-GROUP` (ignoring common container extensions like `.mkv`
/// or `.mp4`) and leading/trailing `[GROUP]` tags used by anime releases.
pub fn extract_release_group(title: &str) -> Option<String> {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return None;
    }

    // Leading `[Group]` tag (e.g. `[GroupA] Show - 01 [1080p].mkv`).
    if let Some(rest) = trimmed.strip_prefix('[')
        && let Some(end) = rest.find(']')
    {
        let group = rest[..end].trim();
        if !group.is_empty() {
            return Some(group.to_string());
        }
    }

    // Strip a trailing container extension before checking `-GROUP` / `[GROUP]`.
    let base = strip_video_ext(trimmed);
    // Strip trailing indexer tags such as `-FLUX[EZTV]` or `-GRP[rartv]` so
    // `-GROUP` is extracted cleanly rather than the trailing bracket tag.
    let without_trailing_brackets = strip_trailing_brackets(base);

    // Trailing `-GROUP` (e.g. `Show.S01E02.1080p.WEB-DL.H264-FLUX`).
    if let Some(idx) = without_trailing_brackets.rfind('-') {
        let candidate = without_trailing_brackets[idx + 1..].trim();
        let valid_group = !candidate.is_empty()
            && !candidate.contains(' ')
            && !candidate.contains('.')
            && candidate
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_');
        if valid_group && idx > 0 {
            return Some(candidate.to_string());
        }
    }

    // Trailing `[GROUP]`.
    if let Some(without_close) = base.strip_suffix(']')
        && let Some(open) = without_close.rfind('[')
    {
        let group = without_close[open + 1..].trim();
        if !group.is_empty() {
            return Some(group.to_string());
        }
    }

    None
}

fn strip_trailing_brackets(mut s: &str) -> &str {
    loop {
        let trimmed = s.trim_end();
        if let Some(without_close) = trimmed.strip_suffix(']')
            && let Some(open) = without_close.rfind('[')
            && open > 0
        {
            s = &without_close[..open];
        } else {
            return trimmed;
        }
    }
}

fn strip_video_ext(title: &str) -> &str {
    for ext in [".mkv", ".mp4", ".avi", ".ts", ".m4v"] {
        if let Some((prefix, suffix)) = title.rsplit_once('.')
            && format!(".{}", suffix.to_ascii_lowercase()) == ext
        {
            return prefix;
        }
    }
    title
}

/// Check whether `title` matches a tracked series's show name, optional
/// quality, and optional release group (ignoring `series.enabled`).
pub fn series_matches_title_criteria(series: &RssSeries, title: &str) -> bool {
    if parse_episode(title).is_none() {
        return false;
    }
    let want_show = normalize_series(&series.name);
    if want_show.is_empty() || series_key(title) != want_show {
        return false;
    }
    if let Some(ref quality) = series.quality {
        let quality = quality.trim();
        if !quality.is_empty() && !matches_quality(title, quality) {
            return false;
        }
    }
    if let Some(ref group) = series.release_group {
        let group = group.trim();
        if !group.is_empty() {
            let found = extract_release_group(title);
            if !found.is_some_and(|g| g.eq_ignore_ascii_case(group)) {
                return false;
            }
        }
    }
    true
}

/// Check whether `title` matches an enabled tracked series's show name,
/// optional quality, and optional release group.
pub fn series_matches_title(series: &RssSeries, title: &str) -> bool {
    series.enabled && series_matches_title_criteria(series, title)
}

/// Decide whether `title` from `feed_name` matches any tracked series whose
/// episode has not already been downloaded.
pub fn decide_series(
    series_list: &[RssSeries],
    feed_name: &str,
    title: &str,
    tracker: &EpisodeTracker,
) -> Option<SeriesMatch> {
    let episode = parse_episode(title)?;
    let key = series_key(title);
    for series in series_list {
        if !series.enabled {
            continue;
        }
        if !series.feed_names.is_empty() && !series.feed_names.iter().any(|f| f == feed_name) {
            continue;
        }
        if !series_matches_title(series, title) {
            continue;
        }
        if tracker.contains(&key, episode) {
            return None;
        }
        return Some(SeriesMatch {
            series_id: series.id.clone(),
            category: series.category.clone(),
            destination_path: series.destination_path.clone(),
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feed titles are untrusted text, and a panic aborts the process.
    #[test]
    fn series_key_accepts_non_ascii_titles() {
        assert_eq!(series_key("Show 2x05 Pok\u{e9}mon"), "show");
        series_key("Pok\u{e9}mon S01E01 1080p");
        series_key("[G] \u{846c}\u{9001} - 05");
    }

    #[test]
    fn crossed_titles_keep_their_series_name() {
        assert_eq!(series_key("Show A 2x05 720p"), "show a");
        assert_eq!(series_key("Show B 2x05 720p"), "show b");
    }

    fn rule(pattern: &str, category: &str) -> RssRule {
        RssRule {
            id: "r1".to_string(),
            name: "rule".to_string(),
            feed_names: vec!["feed".to_string()],
            category: Some(category.to_string()),
            priority: 1,
            match_regex: pattern.to_string(),
            enabled: true,
            track_episodes: true,
        }
    }

    #[test]
    fn rejects_empty_and_oversized_patterns() {
        assert_eq!(
            BoundedPattern::compile("  ").unwrap_err(),
            PatternError::Empty
        );
        let huge = "a".repeat(MAX_REGEX_BYTES + 1);
        assert!(matches!(
            BoundedPattern::compile(&huge),
            Err(PatternError::TooLong { .. })
        ));
    }

    #[test]
    fn rejects_a_pattern_that_does_not_compile() {
        assert!(matches!(
            BoundedPattern::compile("(unclosed"),
            Err(PatternError::Invalid(_))
        ));
        let err = BoundedPattern::compile("(unclosed")
            .unwrap_err()
            .to_string();
        assert_eq!(err, "invalid regex: unclosed group");
    }

    #[test]
    fn matches_a_bounded_pattern_and_ignores_the_tail_of_a_long_title() {
        let pattern = BoundedPattern::compile(r"(?i)ubuntu").unwrap();
        assert!(pattern.is_match("Ubuntu 24.04 desktop"));
        assert!(!pattern.is_match("debian 13"));
        let long = format!("{}ubuntu", "x".repeat(MAX_TITLE_BYTES));
        assert!(!pattern.is_match(&long));
    }

    #[test]
    fn parses_season_episode_markers() {
        assert_eq!(
            parse_episode("Show.Name.S02E05.1080p"),
            Some(Episode {
                season: 2,
                episode: 5
            })
        );
        assert_eq!(
            parse_episode("Show Name - 2x15 - Title"),
            Some(Episode {
                season: 2,
                episode: 15
            })
        );
        assert_eq!(parse_episode("no episode here"), None);
    }

    #[test]
    fn a_rule_downloads_the_first_time_and_skips_a_seen_episode() {
        let rules = vec![rule(r"(?i)show name", "tv")];
        let mut tracker = EpisodeTracker::new();
        let title = "Show Name S01E02 720p";

        assert_eq!(
            decide(&rules, title, &tracker),
            RuleDecision::Download {
                category: Some("tv".to_string()),
                rule_id: "r1".to_string(),
                track_episodes: true,
            }
        );

        let episode = parse_episode(title).unwrap();
        assert!(tracker.record(&series_key(title), episode));
        assert!(!tracker.record(&series_key(title), episode));
        assert_eq!(decide(&rules, title, &tracker), RuleDecision::Skip);
    }

    #[test]
    fn a_later_episode_of_the_same_series_still_matches() {
        let rules = vec![rule(r"(?i)show name", "tv")];
        let mut tracker = EpisodeTracker::new();
        tracker.record(
            &series_key("Show Name S01E02"),
            Episode {
                season: 1,
                episode: 2,
            },
        );

        assert_eq!(
            decide(&rules, "Show Name S01E03", &tracker),
            RuleDecision::Download {
                category: Some("tv".to_string()),
                rule_id: "r1".to_string(),
                track_episodes: true,
            }
        );
        assert_eq!(
            tracker.latest("show name"),
            Some(Episode {
                season: 1,
                episode: 2
            })
        );
    }

    #[test]
    fn a_disabled_rule_never_matches() {
        let mut disabled = rule(r".*", "tv");
        disabled.enabled = false;
        assert_eq!(
            decide(&[disabled], "Show Name S01E01", &EpisodeTracker::new()),
            RuleDecision::Skip
        );
    }

    #[test]
    fn an_invalid_rule_pattern_is_skipped_not_applied() {
        let rules = vec![rule(r"(unclosed", "tv")];
        assert_eq!(
            decide(&rules, "anything", &EpisodeTracker::new()),
            RuleDecision::Skip
        );
    }

    #[test]
    fn a_rule_without_episode_tracking_downloads_a_seen_episode_again() {
        let mut untracked = rule(r"(?i)show name", "tv");
        untracked.track_episodes = false;
        let mut tracker = EpisodeTracker::new();
        let title = "Show Name S01E02 720p";
        tracker.record(&series_key(title), parse_episode(title).unwrap());

        assert_eq!(
            decide(&[untracked], title, &tracker),
            RuleDecision::Download {
                category: Some("tv".to_string()),
                rule_id: "r1".to_string(),
                track_episodes: false,
            }
        );
    }

    fn series(name: &str, quality: Option<&str>, group: Option<&str>) -> RssSeries {
        RssSeries {
            id: "s1".to_string(),
            name: name.to_string(),
            quality: quality.map(str::to_string),
            release_group: group.map(str::to_string),
            feed_names: vec![],
            category: Some("tv".to_string()),
            destination_path: None,
            enabled: true,
            latest_season: None,
            latest_episode: None,
            episode_count: 0,
        }
    }

    #[test]
    fn series_key_handles_dot_separated_and_s_words() {
        assert_eq!(
            series_key("The.Sandman.S01E02.1080p.WEB-DL-FLUX"),
            "the sandman"
        );
        assert_eq!(
            series_key("Better Call Saul S06E01 2160p"),
            "better call saul"
        );
    }

    #[test]
    fn series_key_handles_multibyte_utf8_titles() {
        assert_eq!(
            series_key("[GroupA] Show・Title S01E02 (1080p) [ABC123].mkv"),
            "show title"
        );
        assert_eq!(
            series_key("[Group] Anime・Season 2x05 [1080p].mkv"),
            "anime season"
        );
    }

    #[test]
    fn parses_anime_episode_formats() {
        let ep = |season, episode| Some(Episode { season, episode });

        let dashed = "[GroupA] Example Show! - 47 (1080p) [ABCDEF12].mkv";
        assert_eq!(parse_episode(dashed), ep(1, 47));
        assert_eq!(series_key(dashed), "example show");
        assert!(series_matches_title_criteria(
            &series("Example Show!", Some("1080p"), Some("GroupA")),
            dashed
        ));
        assert!(series_matches_title_criteria(
            &series("Example Show", Some("1080p"), Some("GroupA")),
            dashed
        ));

        let s2 = "[GroupA] Sample Series S2 - 12 (1080p) [12345678].mkv";
        assert_eq!(parse_episode(s2), ep(2, 12));
        assert_eq!(series_key(s2), "sample series");

        let rev = "[GroupA] Another Show. - 12v2 (1080p) [87654321].mkv";
        assert_eq!(parse_episode(rev), ep(1, 12));
        assert_eq!(series_key(rev), "another show");

        let multi_dash = "[GroupA] Demo Title - Omake Shorts - 08 (1080p) [11223344].mkv";
        assert_eq!(parse_episode(multi_dash), ep(1, 8));
        assert_eq!(series_key(multi_dash), "demo title omake shorts");

        let four_digit = "[GroupA] Long Runner - 1225 (1080p) [44332211].mkv";
        assert_eq!(parse_episode(four_digit), ep(1, 1225));
        assert_eq!(series_key(four_digit), "long runner");

        let batch = "[GroupA] Finished Show (49-60) (1080p) [Batch]";
        assert_eq!(parse_episode(batch), None);

        let bracketed_sxe = "[GroupB] SAMPLE SERIES S05E04 1080p WEB-DL AAC2.0 H.265 (Multi-Subs)";
        assert_eq!(parse_episode(bracketed_sxe), ep(5, 4));
        assert_eq!(series_key(bracketed_sxe), "sample series");
        assert!(series_matches_title_criteria(
            &series("Sample Series", Some("1080p"), Some("GroupB")),
            bracketed_sxe
        ));

        let dash_sxe = "[GroupC] Example Show - S02E13 [1080p][HEVC x265 10bit][Multi-Subs]";
        assert_eq!(parse_episode(dash_sxe), ep(2, 13));
        assert_eq!(series_key(dash_sxe), "example show");

        let hyphen_group = "[Group-D] Example Show - 47 [1080p WEB-DL AVC AAC][AABBCCDD]";
        assert_eq!(parse_episode(hyphen_group), ep(1, 47));
        assert_eq!(series_key(hyphen_group), "example show");
        assert!(series_matches_title_criteria(
            &series("Example Show", Some("WEB-DL"), Some("Group-D")),
            hyphen_group
        ));

        let ep_tag = "[GroupE] Sample Series EP22 [WEBDL] [1080p]";
        assert_eq!(parse_episode(ep_tag), ep(1, 22));
        assert_eq!(series_key(ep_tag), "sample series");

        let single_e = "Demo.Title.E08.Episode.Name.WEBRip.x264-GRP";
        assert_eq!(parse_episode(single_e), ep(1, 8));
        assert_eq!(series_key(single_e), "demo title");
    }

    #[test]
    fn extracts_release_group_from_dash_and_brackets() {
        assert_eq!(
            extract_release_group("Severance.S02E03.1080p.WEB-DL.H264-FLUX"),
            Some("FLUX".to_string())
        );
        assert_eq!(
            extract_release_group("Severance.S02E03.1080p.WEB-DL.H264-NTb.mkv"),
            Some("NTb".to_string())
        );
        assert_eq!(
            extract_release_group("[SubsPlease] Frieren - 01 [1080p].mkv"),
            Some("SubsPlease".to_string())
        );
    }

    #[test]
    fn matches_quality_with_separator_normalization() {
        assert!(matches_quality("Show.S01E01.1080p.WEB.DL-FLUX", "WEB-DL"));
        assert!(matches_quality("Show.S01E01.1080p.WEB-DL-FLUX", "1080p"));
        assert!(!matches_quality("Show.S01E01.720p.WEB-DL-FLUX", "1080p"));
        assert!(!matches_quality("Show.S01E01.1720p.WEB-DL-FLUX", "720p"));
    }

    #[test]
    fn decide_series_filters_by_name_quality_group_and_tracks_episodes() {
        let tracked = vec![series("Severance", Some("1080p"), Some("FLUX"))];
        let mut tracker = EpisodeTracker::new();

        let good = "Severance.S02E01.1080p.WEB-DL.H264-FLUX.mkv";
        let wrong_quality = "Severance.S02E01.720p.WEB-DL.H264-FLUX.mkv";
        let wrong_group = "Severance.S02E01.1080p.WEB-DL.H264-NTb.mkv";
        let no_ep = "Severance.2025.Trailer.1080p.WEB-DL-FLUX.mkv";

        assert_eq!(decide_series(&tracked, "tv", wrong_quality, &tracker), None);
        assert_eq!(decide_series(&tracked, "tv", wrong_group, &tracker), None);
        assert_eq!(decide_series(&tracked, "tv", no_ep, &tracker), None);
        assert_eq!(
            decide_series(&tracked, "tv", good, &tracker),
            Some(SeriesMatch {
                series_id: "s1".to_string(),
                category: Some("tv".to_string()),
                destination_path: None,
            })
        );

        tracker.record(&series_key(good), parse_episode(good).unwrap());
        assert_eq!(decide_series(&tracked, "tv", good, &tracker), None);

        let next = "Severance.S02E02.1080p.WEB-DL.H264-FLUX.mkv";
        assert!(decide_series(&tracked, "tv", next, &tracker).is_some());
    }

    #[test]
    fn handles_apostrophes_resolutions_spaced_sxe_indexer_suffix_and_empty_key() {
        assert!(series_matches_title_criteria(
            &series("Grey's Anatomy", None, None),
            "Greys.Anatomy.S21E05.1080p.WEB-DL-GRP.mkv"
        ));
        assert_eq!(parse_episode("Documentary 1920x1080 WEB-DL"), None);
        assert_eq!(parse_episode("Documentary 1280x720 WEB-DL"), None);
        assert_eq!(
            parse_episode("Example Show S02 E05 1080p"),
            Some(Episode {
                season: 2,
                episode: 5,
            })
        );
        assert_eq!(
            extract_release_group("Example.Show.S01E02.1080p.WEB-DL.H264-GRP[indexer]"),
            Some("GRP".to_string())
        );

        let mut tracker = EpisodeTracker::new();
        let ep = Episode {
            season: 1,
            episode: 1,
        };
        assert!(!tracker.record(&series_key("[G] !!! - 01"), ep));
        assert!(!tracker.contains(&series_key("[G] !!! - 01"), ep));
    }

    #[test]
    fn series_keys_keep_letters_of_every_script() {
        assert_eq!(series_key("Pok\u{c9}mon S01E01 1080p"), "pok\u{e9}mon");
        assert_eq!(series_key("[G] \u{846c}\u{9001} - 05"), "\u{846c}\u{9001}");
        assert!(series_matches_title(
            &series("\u{846c}\u{9001}", None, None),
            "[G] \u{846c}\u{9001} - 05 (1080p)"
        ));
        assert!(!series_matches_title(
            &series("\u{846c}\u{9001}", None, None),
            "[G] \u{9032}\u{6483} - 05 (1080p)"
        ));
        assert_eq!(normalize_series("!!! \u{2019}"), "");
        // Stored keys are normalized again when they are loaded.
        for name in ["Pok\u{c9}mon", "\u{130}stanbul", "Grey\u{2019}s Anatomy"] {
            let once = normalize_series(name);
            assert_eq!(normalize_series(&once), once, "{name}");
        }
    }

    #[test]
    fn dates_versions_and_event_names_are_not_episodes() {
        for title in [
            "Show - 2026.12.21",
            "Show - 2026.12.21 1080p WEB",
            "Show - 2026-12-21",
            "Show - 2026_12_21",
            "Show - 2026 12 21",
            "Show - 21.12.2026",
            "Show - 21 Dec 2026",
            "Show - 21 12 2026",
            "Show - 1 2 2026 1080p",
            "Show - 2026 (1080p)",
            "Distro - 24.04",
            "Distro - 24.04.1 LTS (amd64)",
            "Tool - 3.6.2 stable",
            "E3 2025",
            "E3 2025 Press Conference 1080p",
            "Publisher Showcase E3 2025",
            "Artist - Title EP 2025 FLAC",
        ] {
            assert_eq!(parse_episode(title), None, "{title}");
        }
        let ep = |season, episode| Some(Episode { season, episode });
        assert_eq!(parse_episode("Show - 05.1080p.WEB.mkv"), ep(1, 5));
        assert_eq!(parse_episode("Show - 05.mkv"), ep(1, 5));
        assert_eq!(parse_episode("Show - 12 May Day (1080p)"), ep(1, 12));
        assert_eq!(parse_episode("Show EP3 1080p"), ep(1, 3));
        assert_eq!(parse_episode("Show s1e1"), ep(1, 1));
        assert_eq!(parse_episode("Show 2x5"), ep(2, 5));
    }

    #[test]
    fn a_title_without_a_marker_is_its_own_series_key() {
        assert_eq!(series_key("The Expanse Making Of"), "the expanse making of");
    }

    #[test]
    fn resolve_series_destination_supports_literal_and_placeholders() {
        assert_eq!(resolve_series_destination(None, None, None), None);
        assert_eq!(resolve_series_destination(Some("   "), None, None), None);

        let tv_ep = parse_episode("Severance.S02E01.1080p.WEB-DL-FLUX.mkv");
        assert_eq!(
            resolve_series_destination(
                Some("/path/to/tv/show/season 1/"),
                Some("Severance"),
                tv_ep
            ),
            Some("/path/to/tv/show/season 1/".to_string())
        );
        assert_eq!(
            resolve_series_destination(
                Some("/path/to/tv/{show}/season {season}/"),
                Some("Severance"),
                tv_ep
            ),
            Some("/path/to/tv/Severance/season 2/".to_string())
        );
        assert_eq!(
            resolve_series_destination(
                Some("/path/to/tv/show/S{season_padded}"),
                Some("Severance"),
                tv_ep
            ),
            Some("/path/to/tv/show/S02".to_string())
        );
        assert_eq!(
            resolve_series_destination(
                Some("/path/to/tv/show/S{season:02}"),
                Some("Severance"),
                tv_ep
            ),
            Some("/path/to/tv/show/S02".to_string())
        );

        let anime_ep = parse_episode("[SubsPlease] Example Show - 01 (1080p) [ABCDEF12].mkv");
        assert_eq!(
            resolve_series_destination(
                Some("/path/to/anime/{show}/season 1"),
                Some("Example/Show"),
                anime_ep
            ),
            Some("/path/to/anime/Example Show/season 1".to_string())
        );
        assert_eq!(
            resolve_series_destination(
                Some("/path/to/anime/show/season {season}"),
                Some("Example Show"),
                anime_ep
            ),
            Some("/path/to/anime/show/season 1".to_string())
        );

        let anime_s2 = parse_episode("[SubsPlease] Example Show S2 - 12 (1080p) [12345678].mkv");
        assert_eq!(
            resolve_series_destination(
                Some("/path/to/anime/{show}/season {season}"),
                Some("Example Show"),
                anime_s2
            ),
            Some("/path/to/anime/Example Show/season 2".to_string())
        );
        assert_eq!(
            resolve_series_destination(
                Some("/path/to/tv/{show}/season {season}"),
                Some("../secret"),
                tv_ep
            ),
            Some("/path/to/tv/secret/season 2".to_string())
        );
        assert_eq!(
            resolve_series_destination(
                Some("/path/to/tv/{show}/season {season}"),
                Some(".."),
                tv_ep
            ),
            Some("/path/to/tv/{show}/season 2".to_string())
        );
        assert_eq!(
            resolve_series_destination(
                Some("/path/to/tv/{show}/season {season}"),
                Some("Dr. House"),
                tv_ep
            ),
            Some("/path/to/tv/Dr. House/season 2".to_string())
        );
    }
}
