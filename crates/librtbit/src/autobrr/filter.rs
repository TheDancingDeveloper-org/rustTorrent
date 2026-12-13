//! The release filter engine.

use regex::{Regex, RegexBuilder};

use super::models::{Filter, FilterVerdict, Release};
use super::parse::{format_size, parse_size};

const MAX_PATTERN_BYTES: usize = 2048;
const REGEX_SIZE_LIMIT: usize = 1 << 20;

/// What the engine needs to know about past grabs.
pub trait GrabHistory {
    /// Grabs made by `filter_id` at or after `since` (unix seconds; `None` = ever).
    fn grabs_since(&self, filter_id: &str, since: Option<i64>) -> u32;
    /// Whether a release with this normalised name was already grabbed.
    fn already_grabbed(&self, normalized: &str) -> bool;
}

/// No history: nothing grabbed yet. Used by dry runs that ignore limits.
pub struct NoHistory;

impl GrabHistory for NoHistory {
    fn grabs_since(&self, _: &str, _: Option<i64>) -> u32 {
        0
    }
    fn already_grabbed(&self, _: &str) -> bool {
        false
    }
}

/// A filter with its patterns compiled and sizes parsed.
pub struct CompiledFilter {
    pub filter: Filter,
    match_releases: Vec<Regex>,
    except_releases: Vec<Regex>,
    min_size: Option<u64>,
    max_size: Option<u64>,
    years: Vec<(u16, u16)>,
}

fn glob_to_regex(glob: &str) -> String {
    let mut out = String::from("^");
    for c in glob.chars() {
        match c {
            '*' => out.push_str(".*"),
            '?' => out.push('.'),
            c => out.push_str(&regex::escape(&c.to_string())),
        }
    }
    out.push('$');
    out
}

fn compile_patterns(list: &[String], use_regex: bool) -> anyhow::Result<Vec<Regex>> {
    let mut out = Vec::new();
    for entry in list {
        // In glob mode a single entry may hold a comma-separated list, as in
        // autobrr. A regex keeps its commas.
        let parts: Vec<&str> = if use_regex {
            vec![entry.as_str()]
        } else {
            entry.split(',').collect()
        };
        for p in parts {
            let p = p.trim();
            if p.is_empty() {
                continue;
            }
            if p.len() > MAX_PATTERN_BYTES {
                anyhow::bail!("pattern longer than {MAX_PATTERN_BYTES} bytes");
            }
            let source = if use_regex {
                p.to_string()
            } else {
                glob_to_regex(p)
            };
            let re = RegexBuilder::new(&source)
                .case_insensitive(true)
                .size_limit(REGEX_SIZE_LIMIT)
                .build()
                .map_err(|e| anyhow::anyhow!("invalid pattern {p:?}: {e}"))?;
            out.push(re);
        }
    }
    Ok(out)
}

fn parse_years(s: &str) -> anyhow::Result<Vec<(u16, u16)>> {
    let mut out = Vec::new();
    for part in s.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (a, b) = match part.split_once('-') {
            Some((a, b)) => (a.trim(), b.trim()),
            None => (part, part),
        };
        let a: u16 = a
            .parse()
            .map_err(|_| anyhow::anyhow!("invalid year {a:?}"))?;
        let b: u16 = b
            .parse()
            .map_err(|_| anyhow::anyhow!("invalid year {b:?}"))?;
        out.push((a.min(b), a.max(b)));
    }
    Ok(out)
}

fn parse_size_field(name: &str, v: &Option<String>) -> anyhow::Result<Option<u64>> {
    match v.as_deref().map(str::trim) {
        None | Some("") => Ok(None),
        Some(s) => parse_size(s)
            .map(Some)
            .ok_or_else(|| anyhow::anyhow!("invalid {name} {s:?}")),
    }
}

/// Case-insensitive membership; an empty list allows everything.
fn in_list(list: &[String], value: Option<&str>) -> bool {
    list.is_empty() || value.is_some_and(|v| list.iter().any(|l| l.trim().eq_ignore_ascii_case(v)))
}

fn any_in_list(list: &[String], values: &[String]) -> bool {
    values
        .iter()
        .any(|v| list.iter().any(|l| l.trim().eq_ignore_ascii_case(v)))
}

/// Categories match exactly or by prefix (`Movies` matches `Movies/UHD`) and
/// accept globs.
fn category_matches(pattern: &str, category: &str) -> bool {
    let p = pattern.trim();
    if p.contains('*') || p.contains('?') {
        return RegexBuilder::new(&glob_to_regex(p))
            .case_insensitive(true)
            .build()
            .is_ok_and(|re| re.is_match(category));
    }
    let (p, c) = (p.to_lowercase(), category.to_lowercase());
    c == p || c.starts_with(&format!("{p}/")) || c.starts_with(&format!("{p} "))
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl CompiledFilter {
    /// Compile `filter`, refusing invalid patterns, sizes and years.
    pub fn new(filter: Filter) -> anyhow::Result<Self> {
        if filter.id.trim().is_empty() {
            anyhow::bail!("filter id is empty");
        }
        let match_releases = compile_patterns(&filter.match_releases, filter.use_regex)?;
        let except_releases = compile_patterns(&filter.except_releases, filter.use_regex)?;
        let min_size = parse_size_field("min_size", &filter.min_size)?;
        let max_size = parse_size_field("max_size", &filter.max_size)?;
        if let (Some(a), Some(b)) = (min_size, max_size)
            && a > b
        {
            anyhow::bail!("min_size is larger than max_size");
        }
        let years = match &filter.years {
            Some(y) => parse_years(y)?,
            None => Vec::new(),
        };
        Ok(Self {
            filter,
            match_releases,
            except_releases,
            min_size,
            max_size,
            years,
        })
    }

    /// Check every criterion and return all that fail.
    pub fn evaluate(&self, release: &Release, history: &dyn GrabHistory) -> FilterVerdict {
        let f = &self.filter;
        let mut reasons = Vec::new();

        if !f.enabled {
            reasons.push("filter disabled".to_string());
        }
        if !f.indexers.is_empty()
            && !f
                .indexers
                .iter()
                .any(|i| i.eq_ignore_ascii_case(&release.indexer_id))
        {
            reasons.push(format!("indexer {} not selected", release.indexer_id));
        }

        let name = &release.name;
        if !self.match_releases.is_empty() && !self.match_releases.iter().any(|r| r.is_match(name))
        {
            reasons.push("name does not match any match_releases pattern".to_string());
        }
        if let Some(r) = self.except_releases.iter().find(|r| r.is_match(name)) {
            reasons.push(format!("name matches except pattern {:?}", r.as_str()));
        }

        let category = release.category.as_deref().unwrap_or("");
        if !f.match_categories.is_empty()
            && !f
                .match_categories
                .iter()
                .any(|p| category_matches(p, category))
        {
            reasons.push(format!("category {category:?} not in match_categories"));
        }
        if let Some(p) = f
            .except_categories
            .iter()
            .find(|p| !category.is_empty() && category_matches(p, category))
        {
            reasons.push(format!("category {category:?} excluded by {p:?}"));
        }

        if !f.match_tags.is_empty() && !any_in_list(&f.match_tags, &release.tags) {
            reasons.push("release has none of match_tags".to_string());
        }
        if any_in_list(&f.except_tags, &release.tags) {
            reasons.push("release has an except tag".to_string());
        }
        if f.freeleech_only && !release.freeleech {
            reasons.push("not freeleech".to_string());
        }

        if self.min_size.is_some() || self.max_size.is_some() {
            match release.size {
                None => reasons.push("size unknown".to_string()),
                Some(size) => {
                    if let Some(min) = self.min_size
                        && size < min
                    {
                        reasons.push(format!(
                            "size {} below min {}",
                            format_size(size),
                            format_size(min)
                        ));
                    }
                    if let Some(max) = self.max_size
                        && size > max
                    {
                        reasons.push(format!(
                            "size {} above max {}",
                            format_size(size),
                            format_size(max)
                        ));
                    }
                }
            }
        }

        let checks: [(&str, &[String], Option<&str>); 3] = [
            ("resolution", &f.resolutions, release.resolution.as_deref()),
            ("source", &f.sources, release.source.as_deref()),
            ("codec", &f.codecs, release.codec.as_deref()),
        ];
        for (label, list, value) in checks {
            if !in_list(list, value) {
                reasons.push(format!(
                    "{label} {} not allowed",
                    value.unwrap_or("unknown")
                ));
            }
        }
        if !f.hdr.is_empty() && !any_in_list(&f.hdr, &release.hdr) {
            reasons.push("no allowed HDR format".to_string());
        }

        let group = release.group.as_deref();
        if !in_list(&f.match_groups, group) {
            reasons.push(format!("group {} not allowed", group.unwrap_or("unknown")));
        }
        if !f.except_groups.is_empty() && group.is_some() && in_list(&f.except_groups, group) {
            reasons.push(format!("group {} excluded", group.unwrap_or_default()));
        }

        let uploader = release.uploader.as_deref();
        if !in_list(&f.match_uploaders, uploader) {
            reasons.push(format!(
                "uploader {} not allowed",
                uploader.unwrap_or("unknown")
            ));
        }
        if !f.except_uploaders.is_empty()
            && uploader.is_some()
            && in_list(&f.except_uploaders, uploader)
        {
            reasons.push(format!(
                "uploader {} excluded",
                uploader.unwrap_or_default()
            ));
        }

        if !self.years.is_empty() {
            match release.year {
                Some(y) if self.years.iter().any(|(a, b)| (*a..=*b).contains(&y)) => {}
                Some(y) => reasons.push(format!("year {y} not allowed")),
                None => reasons.push("year unknown".to_string()),
            }
        }

        if f.dedupe && history.already_grabbed(&release.normalized) {
            reasons.push("already grabbed".to_string());
        }

        if let Some(max) = f.max_downloads {
            let since = f.max_downloads_window.seconds().map(|s| now_unix() - s);
            let count = history.grabs_since(&f.id, since);
            if count >= max {
                reasons.push(format!(
                    "max downloads reached ({count}/{max} per {:?})",
                    f.max_downloads_window
                ));
            }
        }

        FilterVerdict {
            filter_id: f.id.clone(),
            filter_name: f.name.clone(),
            matched: reasons.is_empty(),
            reasons,
        }
    }
}

/// Evaluate every filter, highest priority first. Returns all verdicts and
/// the index (into the verdicts) of the first match.
pub fn evaluate_all(
    filters: &[CompiledFilter],
    release: &Release,
    history: &dyn GrabHistory,
) -> (Vec<FilterVerdict>, Option<usize>) {
    let mut order: Vec<&CompiledFilter> = filters.iter().collect();
    order.sort_by(|a, b| {
        b.filter
            .priority
            .cmp(&a.filter.priority)
            .then_with(|| a.filter.name.cmp(&b.filter.name))
    });
    let verdicts: Vec<FilterVerdict> = order
        .into_iter()
        .map(|f| f.evaluate(release, history))
        .collect();
    let first = verdicts.iter().position(|v| v.matched);
    (verdicts, first)
}

#[cfg(test)]
pub(crate) mod tests_support {
    use crate::autobrr::models::{DownloadWindow, Filter, FilterActions};

    /// A filter with no criteria set: it matches every release.
    pub(crate) fn filter(id: &str) -> Filter {
        Filter {
            id: id.into(),
            name: id.into(),
            enabled: true,
            priority: 0,
            indexers: vec![],
            match_releases: vec![],
            except_releases: vec![],
            use_regex: false,
            match_categories: vec![],
            except_categories: vec![],
            match_tags: vec![],
            except_tags: vec![],
            freeleech_only: false,
            min_size: None,
            max_size: None,
            resolutions: vec![],
            sources: vec![],
            codecs: vec![],
            hdr: vec![],
            match_groups: vec![],
            except_groups: vec![],
            match_uploaders: vec![],
            except_uploaders: vec![],
            years: None,
            max_downloads: None,
            max_downloads_window: DownloadWindow::Day,
            dedupe: true,
            actions: FilterActions::default(),
            webhooks: vec![],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autobrr::parse::{ReleaseMeta, normalize_name};

    fn base_filter() -> Filter {
        let mut f = tests_support::filter("f1");
        f.name = "Filter".into();
        f
    }

    fn release(name: &str) -> Release {
        let m = ReleaseMeta::from_name(name);
        Release {
            indexer_id: "t1".into(),
            name: name.into(),
            normalized: normalize_name(name),
            category: Some("Movies/HD".into()),
            size: Some(5 * 1024 * 1024 * 1024),
            uploader: Some("anon".into()),
            tags: vec!["hd".into()],
            resolution: m.resolution,
            source: m.source,
            codec: m.codec,
            hdr: m.hdr,
            group: m.group,
            year: m.year,
            ..Default::default()
        }
    }

    struct Hist {
        grabbed: Vec<String>,
        count: u32,
    }
    impl GrabHistory for Hist {
        fn grabs_since(&self, _: &str, _: Option<i64>) -> u32 {
            self.count
        }
        fn already_grabbed(&self, n: &str) -> bool {
            self.grabbed.iter().any(|g| g == n)
        }
    }

    #[test]
    fn empty_filter_matches_everything() {
        let f = CompiledFilter::new(base_filter()).unwrap();
        let v = f.evaluate(&release("A.Movie.2020.1080p.WEB-DL.x264-G"), &NoHistory);
        assert!(v.matched, "{:?}", v.reasons);
    }

    #[test]
    fn glob_and_except() {
        let mut f = base_filter();
        f.match_releases = vec!["*movie*, Other*".into()];
        f.except_releases = vec!["*CAM*".into()];
        let f = CompiledFilter::new(f).unwrap();
        assert!(
            f.evaluate(&release("A.Movie.2020.1080p-G"), &NoHistory)
                .matched
        );
        assert!(f.evaluate(&release("Other.Thing-G"), &NoHistory).matched);
        let v = f.evaluate(&release("A.Movie.CAM-G"), &NoHistory);
        assert!(!v.matched);
        assert_eq!(v.reasons.len(), 1);
        assert!(!f.evaluate(&release("Nothing-G"), &NoHistory).matched);
    }

    #[test]
    fn regex_mode() {
        let mut f = base_filter();
        f.use_regex = true;
        f.match_releases = vec![r"^show\.name\.s\d{2}e\d{2}".into()];
        let f = CompiledFilter::new(f).unwrap();
        assert!(
            f.evaluate(&release("Show.Name.S01E02.720p-X"), &NoHistory)
                .matched
        );
        assert!(!f.evaluate(&release("Show.Name.2020-X"), &NoHistory).matched);
    }

    #[test]
    fn size_resolution_source_codec_hdr_group_year() {
        let mut f = base_filter();
        f.min_size = Some("1 GB".into());
        f.max_size = Some("10GB".into());
        f.resolutions = vec!["2160p".into()];
        f.sources = vec!["Remux".into()];
        f.codecs = vec!["H.265".into()];
        f.hdr = vec!["DV".into()];
        f.match_groups = vec!["grp".into()];
        f.years = Some("2019-2021, 2024".into());
        let f = CompiledFilter::new(f).unwrap();
        let ok = release("Film.2024.2160p.BluRay.REMUX.DV.HEVC-GRP");
        assert!(f.evaluate(&ok, &NoHistory).matched);
        let bad = release("Film.2018.1080p.WEB-DL.x264-OTHER");
        let v = f.evaluate(&bad, &NoHistory);
        assert!(!v.matched);
        // resolution, source, codec, hdr, group, year
        assert_eq!(v.reasons.len(), 6, "{:?}", v.reasons);
        let mut big = ok.clone();
        big.size = Some(20 * 1024 * 1024 * 1024);
        let v = f.evaluate(&big, &NoHistory);
        assert!(v.reasons[0].starts_with("size 20.00 GiB above max"));
    }

    #[test]
    fn categories_tags_freeleech_uploader() {
        let mut f = base_filter();
        f.match_categories = vec!["movies".into()];
        f.except_categories = vec!["*/SD".into()];
        f.match_tags = vec!["HD".into()];
        f.except_tags = vec!["internal".into()];
        f.freeleech_only = true;
        f.except_uploaders = vec!["spammer".into()];
        let f = CompiledFilter::new(f).unwrap();
        let mut r = release("X-G");
        r.freeleech = true;
        assert!(f.evaluate(&r, &NoHistory).matched);
        r.category = Some("Movies/SD".into());
        r.tags.push("internal".into());
        r.freeleech = false;
        r.uploader = Some("Spammer".into());
        let v = f.evaluate(&r, &NoHistory);
        assert_eq!(v.reasons.len(), 4, "{:?}", v.reasons);
    }

    #[test]
    fn dedupe_and_max_downloads() {
        let mut f = base_filter();
        f.max_downloads = Some(2);
        let f = CompiledFilter::new(f).unwrap();
        let r = release("A.Movie-G");
        let h = Hist {
            grabbed: vec![r.normalized.clone()],
            count: 2,
        };
        let v = f.evaluate(&r, &h);
        assert_eq!(v.reasons.len(), 2, "{:?}", v.reasons);
        let h = Hist {
            grabbed: vec![],
            count: 1,
        };
        assert!(f.evaluate(&r, &h).matched);
    }

    #[test]
    fn invalid_filters_are_refused() {
        let mut f = base_filter();
        f.use_regex = true;
        f.match_releases = vec!["(".into()];
        assert!(CompiledFilter::new(f).is_err());
        let mut f = base_filter();
        f.min_size = Some("big".into());
        assert!(CompiledFilter::new(f).is_err());
        let mut f = base_filter();
        f.min_size = Some("2GB".into());
        f.max_size = Some("1GB".into());
        assert!(CompiledFilter::new(f).is_err());
        let mut f = base_filter();
        f.years = Some("20x".into());
        assert!(CompiledFilter::new(f).is_err());
    }

    #[test]
    fn priority_orders_evaluation() {
        let mut low = base_filter();
        low.id = "low".into();
        low.name = "low".into();
        let mut high = base_filter();
        high.id = "high".into();
        high.name = "high".into();
        high.priority = 10;
        let filters = vec![
            CompiledFilter::new(low).unwrap(),
            CompiledFilter::new(high).unwrap(),
        ];
        let (verdicts, first) = evaluate_all(&filters, &release("X-G"), &NoHistory);
        assert_eq!(verdicts[first.unwrap()].filter_id, "high");
    }

    #[test]
    fn indexer_selection() {
        let mut f = base_filter();
        f.indexers = vec!["other".into()];
        let f = CompiledFilter::new(f).unwrap();
        assert!(!f.evaluate(&release("X-G"), &NoHistory).matched);
    }
}
