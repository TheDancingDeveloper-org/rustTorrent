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
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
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
        let episodes = self.seen.entry(normalize_series(series)).or_default();
        if episodes.contains(&episode) {
            return false;
        }
        episodes.push(episode);
        true
    }

    pub fn contains(&self, series: &str, episode: Episode) -> bool {
        self.seen
            .get(&normalize_series(series))
            .is_some_and(|episodes| episodes.contains(&episode))
    }

    /// The latest episode recorded for a series, if any.
    pub fn latest(&self, series: &str) -> Option<Episode> {
        self.seen
            .get(&normalize_series(series))
            .and_then(|episodes| episodes.iter().copied().max())
    }
}

fn normalize_series(series: &str) -> String {
    series
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

/// Pull a season and episode out of a title.
///
/// Accepts `S02E05`, `s2e5` and `2x05`. Anything else is not an episode, so a
/// rule that requires one leaves it alone.
pub fn parse_episode(title: &str) -> Option<Episode> {
    let lower = title.to_ascii_lowercase();
    if let Some(episode) = parse_tagged(&lower) {
        return Some(episode);
    }
    parse_crossed(&lower)
}

fn parse_tagged(lower: &str) -> Option<Episode> {
    let bytes = lower.as_bytes();
    let mut index = 0;
    while index + 4 < bytes.len() {
        let at_boundary = index == 0 || !bytes[index - 1].is_ascii_alphanumeric();
        if bytes[index] == b's'
            && at_boundary
            && let Some((season, after_season)) = read_number(lower, index + 1)
            && bytes.get(after_season) == Some(&b'e')
            && let Some((episode, _)) = read_number(lower, after_season + 1)
            && season > 0
            && episode > 0
        {
            return Some(Episode { season, episode });
        }
        index += 1;
    }
    None
}

fn parse_crossed(lower: &str) -> Option<Episode> {
    (0..lower.len()).find_map(|index| crossed_at(lower, index))
}

/// An `NxM` marker starting exactly at byte `index`. The leading digit check
/// also keeps callers from needing `index` to be a character boundary.
fn crossed_at(lower: &str, index: usize) -> Option<Episode> {
    let bytes = lower.as_bytes();
    let at_boundary = index == 0 || !bytes[index - 1].is_ascii_alphanumeric();
    if !bytes[index].is_ascii_digit() || !at_boundary {
        return None;
    }
    let (season, after_season) = read_number(lower, index)?;
    if bytes.get(after_season) != Some(&b'x') {
        return None;
    }
    let (episode, _) = read_number(lower, after_season + 1)?;
    (season > 0 && episode > 0).then_some(Episode { season, episode })
}

fn read_number(text: &str, start: usize) -> Option<(u32, usize)> {
    let bytes = text.as_bytes();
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

/// The series a title belongs to: everything before the episode marker, or the
/// whole title when there is none.
pub fn series_key(title: &str) -> String {
    let lower = title.to_ascii_lowercase();
    let tagged = find_tagged(&lower).unwrap_or(lower.len());
    let crossed = find_crossed(&lower).unwrap_or(lower.len());
    let fallback = lower
        .find(" s")
        .or_else(|| lower.find(" e"))
        .unwrap_or(lower.len());
    let end = if tagged < lower.len() || crossed < lower.len() {
        tagged.min(crossed)
    } else {
        fallback
    };
    normalize_series(&lower[..end])
}

fn find_tagged(lower: &str) -> Option<usize> {
    let bytes = lower.as_bytes();
    let mut index = 0;
    while index + 4 < bytes.len() {
        let at_boundary = index == 0 || !bytes[index - 1].is_ascii_alphanumeric();
        if bytes[index] == b's'
            && at_boundary
            && let Some((season, after_season)) = read_number(lower, index + 1)
            && bytes.get(after_season) == Some(&b'e')
            && let Some((episode, _)) = read_number(lower, after_season + 1)
            && season > 0
            && episode > 0
        {
            return Some(index);
        }
        index += 1;
    }
    None
}

fn find_crossed(lower: &str) -> Option<usize> {
    (0..lower.len()).find(|&index| crossed_at(lower, index).is_some())
}

/// Decision returned when checking tracked series against a feed item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesMatch {
    pub series_id: String,
    pub category: Option<String>,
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

    // Leading `[Group]` tag (e.g. `[SubsPlease] Show - 01 [1080p].mkv`).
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

    // Trailing `-GROUP` (e.g. `Show.S01E02.1080p.WEB-DL.H264-FLUX`).
    if let Some(idx) = base.rfind('-') {
        let candidate = base[idx + 1..].trim();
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
            })
        );

        tracker.record(&series_key(good), parse_episode(good).unwrap());
        assert_eq!(decide_series(&tracked, "tv", good, &tracker), None);

        let next = "Severance.S02E02.1080p.WEB-DL.H264-FLUX.mkv";
        assert!(decide_series(&tracked, "tv", next, &tracker).is_some());
    }
}
