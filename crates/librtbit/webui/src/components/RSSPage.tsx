import { useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import {
  BsPlus,
  BsPencil,
  BsTrash,
  BsDownload,
  BsCheckCircleFill,
  BsBell,
  BsUpload,
} from "react-icons/bs";
import { GoSearch, GoX } from "react-icons/go";
import debounce from "lodash.debounce";
import { APIContext } from "../context";
import { RssAPI } from "../http-api";
import { formatDuration } from "../helper/formatDuration.js";
import {
  FlexgetSeriesEntry,
  parseFlexgetSeriesYaml,
} from "../helper/flexgetImport";
import {
  collectSeriesSuggestions,
  deriveSeriesPrefillFromItem,
  formatDirSuggestion,
  loadSeriesDefaults,
  parentDirForAutocomplete,
  parseSeriesNames,
  RssSeriesPrefill,
  saveSeriesDefaults,
} from "../helper/rssSeriesPrefs";
import { useRssStore } from "../stores/rssStore";
import { useErrorStore } from "../stores/errorStore";
import {
  RssFeedConfig,
  RssItem,
  RssNotificationKind,
  RssNotificationTarget,
  RssRule,
  RssRuleEpisode,
  RssSeries,
  RssSeriesMatch,
  ErrorDetails,
} from "../api-types";
import {
  countPendingCatchUpEpisodes,
  episodeMarker,
  matchedDate,
  ruleTracksEpisodes,
  seriesFeedsLabel,
  seriesGroupLabel,
  seriesLatestLabel,
  seriesQualityLabel,
} from "../helper/rssEpisodes";
import {
  getRssItemSearchWarnings,
  matchesRssFeedSearch,
  matchesRssItemSearch,
  matchesRssNotificationSearch,
  matchesRssRuleSearch,
  matchesRssSeriesSearch,
} from "../helper/rssFilters";
import { Spinner } from "./Spinner";
import { SortIcon } from "./SortIcon";
import { formatBytes } from "../helper/formatBytes";
import {
  RSS_ITEM_SORT_COLUMNS,
  RSS_ITEM_SORT_LABELS,
  RssItemSortColumn,
  sortRssItems,
} from "../helper/rssItemsSort";
import { nextSort, SortToggleDirection } from "../helper/sortToggle";

// ---------------------------------------------------------------------------
// Shared styles
// ---------------------------------------------------------------------------

const fieldCls =
  "bg-surface border border-divider rounded focus-ring focus:border-primary";
const inputCls = `w-full px-2 py-1.5 text-sm ${fieldCls}`;
const selectSmCls = `text-xs px-2 py-1 ${fieldCls}`;
const labelCls = "block text-xs font-medium text-secondary mb-1";
const errorCls = "text-xs text-error bg-error-bg/10 px-2 py-1 rounded";

const enabledBadgeCls = (enabled: boolean) =>
  `text-xs px-1.5 py-0.5 rounded ${
    enabled
      ? "bg-success-bg/15 text-success"
      : "bg-surface-sunken text-secondary"
  }`;

// ---------------------------------------------------------------------------
// Narrow layout: below `sm` the tables become stacked rows
// (title, then a meta line, then status and actions).
// ---------------------------------------------------------------------------

const StackedList: React.FC<{
  label: string;
  empty: string;
  children: React.ReactNode[];
}> = ({ label, empty, children }) => (
  <ul aria-label={label} className="sm:hidden divide-y divide-divider">
    {children.length > 0 ? (
      children
    ) : (
      <li className="px-4 py-8 text-center text-secondary text-sm">{empty}</li>
    )}
  </ul>
);

const StackedRow: React.FC<{
  title: string;
  meta: (string | null | undefined)[];
  status: React.ReactNode;
  actions: React.ReactNode;
  onTitleClick?: () => void;
}> = ({ title, meta, status, actions, onTitleClick }) => (
  <li className="px-3 py-2 space-y-1">
    {onTitleClick ? (
      <button
        type="button"
        onClick={onTitleClick}
        className="text-sm font-medium break-words text-left hover:text-primary hover:underline cursor-pointer focus-ring rounded"
      >
        {title}
      </button>
    ) : (
      <div className="text-sm font-medium break-words">{title}</div>
    )}
    <div className="text-xs text-secondary truncate">
      {meta.filter(Boolean).join(" · ")}
    </div>
    <div className="flex items-center justify-between gap-2">
      {status}
      <div className="flex gap-1">{actions}</div>
    </div>
  </li>
);

// ---------------------------------------------------------------------------
// Feed Modal
// ---------------------------------------------------------------------------

const FeedModal: React.FC<{
  isOpen: boolean;
  onClose: () => void;
  feed?: RssFeedConfig | null;
  onSaved: () => void;
}> = ({ isOpen, onClose, feed, onSaved }) => {
  const [name, setName] = useState("");
  const [url, setUrl] = useState("");
  const [pollInterval, setPollInterval] = useState(900);
  const [category, setCategory] = useState("");
  const [filterRegex, setFilterRegex] = useState("");
  const [enabled, setEnabled] = useState(true);
  const [autoDownload, setAutoDownload] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (feed) {
      setName(feed.name);
      setUrl(feed.url);
      setPollInterval(feed.poll_interval_secs);
      setCategory(feed.category ?? "");
      setFilterRegex(feed.filter_regex ?? "");
      setEnabled(feed.enabled);
      setAutoDownload(feed.auto_download);
    } else {
      setName("");
      setUrl("");
      setPollInterval(900);
      setCategory("");
      setFilterRegex("");
      setEnabled(true);
      setAutoDownload(false);
    }
    setError(null);
  }, [feed, isOpen]);

  if (!isOpen) return null;

  const handleSave = async () => {
    if (!name.trim() || !url.trim()) {
      setError("Name and URL are required");
      return;
    }
    setSaving(true);
    setError(null);
    try {
      const feedConfig: RssFeedConfig = {
        name: name.trim(),
        url: url.trim(),
        poll_interval_secs: pollInterval,
        category: category.trim() || null,
        filter_regex: filterRegex.trim() || null,
        enabled,
        auto_download: autoDownload,
      };
      if (feed) {
        await RssAPI.updateFeed(feed.name, feedConfig);
      } else {
        await RssAPI.addFeed(feedConfig);
      }
      onSaved();
      onClose();
    } catch (e: any) {
      setError(e?.text || e?.message || "Failed to save feed");
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/50">
      <div className="bg-surface-raised rounded-lg shadow-xl w-full max-w-md mx-4">
        <div className="px-4 py-3 border-b border-divider">
          <h2 className="text-base font-semibold">
            {feed ? "Edit Feed" : "Add Feed"}
          </h2>
        </div>
        <div className="px-4 py-3 space-y-3">
          {error && (
            <div className={errorCls} role="alert">
              {error}
            </div>
          )}
          <div>
            <label className={labelCls}>Name</label>
            <input
              className={inputCls}
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder="My Feed"
              disabled={!!feed}
            />
          </div>
          <div>
            <label className={labelCls}>URL</label>
            <input
              className={inputCls}
              value={url}
              onChange={(e) => setUrl(e.target.value)}
              placeholder="https://example.com/rss"
            />
          </div>
          <div className="grid grid-cols-2 gap-3">
            <div>
              <label className={labelCls}>Poll Interval (sec)</label>
              <input
                type="number"
                className={inputCls}
                value={pollInterval}
                onChange={(e) => setPollInterval(Number(e.target.value) || 900)}
              />
            </div>
            <div>
              <label className={labelCls}>Category</label>
              <input
                className={inputCls}
                value={category}
                onChange={(e) => setCategory(e.target.value)}
                placeholder="Optional"
              />
            </div>
          </div>
          <div>
            <label className={labelCls}>Filter Regex</label>
            <input
              className={inputCls}
              value={filterRegex}
              onChange={(e) => setFilterRegex(e.target.value)}
              placeholder="Optional title filter"
            />
          </div>
          <div className="flex items-center gap-4">
            <label className="flex items-center gap-1.5 text-sm">
              <input
                type="checkbox"
                checked={enabled}
                onChange={(e) => setEnabled(e.target.checked)}
              />
              Enabled
            </label>
            <label className="flex items-center gap-1.5 text-sm">
              <input
                type="checkbox"
                checked={autoDownload}
                onChange={(e) => setAutoDownload(e.target.checked)}
              />
              Auto-download
            </label>
          </div>
        </div>
        <div className="flex justify-end gap-2 px-4 py-3 border-t border-divider">
          <button
            onClick={onClose}
            className="px-3 py-1.5 text-sm text-secondary hover:text-text rounded border border-divider cursor-pointer"
          >
            Cancel
          </button>
          <button
            onClick={handleSave}
            disabled={saving}
            className="px-3 py-1.5 text-sm text-white bg-primary hover:bg-primary/90 rounded disabled:opacity-50 cursor-pointer"
          >
            {saving ? "Saving..." : "Save"}
          </button>
        </div>
      </div>
    </div>
  );
};

// ---------------------------------------------------------------------------
// Rule Modal
// ---------------------------------------------------------------------------

const RuleModal: React.FC<{
  isOpen: boolean;
  onClose: () => void;
  rule?: RssRule | null;
  feedNames: string[];
  onSaved: () => void;
}> = ({ isOpen, onClose, rule, feedNames, onSaved }) => {
  const [name, setName] = useState("");
  const [selectedFeeds, setSelectedFeeds] = useState<string[]>([]);
  const [category, setCategory] = useState("");
  const [priority, setPriority] = useState(1);
  const [matchRegex, setMatchRegex] = useState("");
  const [enabled, setEnabled] = useState(true);
  const [trackEpisodes, setTrackEpisodes] = useState(true);
  const [episodes, setEpisodes] = useState<RssRuleEpisode[] | null>(null);
  const [episodesError, setEpisodesError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    setEpisodes(null);
    setEpisodesError(null);
    if (!rule || !isOpen) return;
    let cancelled = false;
    RssAPI.getRuleEpisodes(rule.id)
      .then((list) => {
        if (!cancelled) setEpisodes(list);
      })
      .catch((e: any) => {
        if (!cancelled)
          setEpisodesError(e?.text || e?.message || "Failed to load episodes");
      });
    return () => {
      cancelled = true;
    };
  }, [rule, isOpen]);

  useEffect(() => {
    if (rule) {
      setName(rule.name);
      setSelectedFeeds(rule.feed_names);
      setCategory(rule.category ?? "");
      setPriority(rule.priority);
      setMatchRegex(rule.match_regex);
      setEnabled(rule.enabled);
      setTrackEpisodes(ruleTracksEpisodes(rule));
    } else {
      setName("");
      setSelectedFeeds([]);
      setCategory("");
      setPriority(1);
      setMatchRegex("");
      setEnabled(true);
      setTrackEpisodes(true);
    }
    setError(null);
  }, [rule, isOpen]);

  if (!isOpen) return null;

  const toggleFeed = (feed: string) => {
    setSelectedFeeds((prev) =>
      prev.includes(feed) ? prev.filter((f) => f !== feed) : [...prev, feed],
    );
  };

  const handleSave = async () => {
    if (!name.trim() || !matchRegex.trim()) {
      setError("Name and match regex are required");
      return;
    }
    if (selectedFeeds.length === 0) {
      setError("Select at least one feed");
      return;
    }
    setSaving(true);
    setError(null);
    try {
      const body = {
        name: name.trim(),
        feed_names: selectedFeeds,
        category: category.trim() || null,
        priority,
        match_regex: matchRegex.trim(),
        enabled,
        track_episodes: trackEpisodes,
      };
      if (rule) {
        await RssAPI.updateRule(rule.id, body);
      } else {
        await RssAPI.addRule(body);
      }
      onSaved();
      onClose();
    } catch (e: any) {
      setError(e?.text || e?.message || "Failed to save rule");
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/50">
      <div className="bg-surface-raised rounded-lg shadow-xl w-full max-w-md mx-4">
        <div className="px-4 py-3 border-b border-divider">
          <h2 className="text-base font-semibold">
            {rule ? "Edit Rule" : "Add Rule"}
          </h2>
        </div>
        <div className="px-4 py-3 space-y-3">
          {error && (
            <div className={errorCls} role="alert">
              {error}
            </div>
          )}
          <div>
            <label className={labelCls}>Name</label>
            <input
              className={inputCls}
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder="Rule name"
            />
          </div>
          <div>
            <label className={labelCls}>Match Regex</label>
            <input
              className={inputCls}
              value={matchRegex}
              onChange={(e) => setMatchRegex(e.target.value)}
              placeholder="e.g. 1080p.*HEVC"
            />
          </div>
          <div>
            <label className={labelCls}>Feeds</label>
            <div className="flex flex-wrap gap-1.5">
              {feedNames.map((f) => (
                <label
                  key={f}
                  className="flex items-center gap-1 text-xs bg-surface px-2 py-1 rounded border border-divider"
                >
                  <input
                    type="checkbox"
                    checked={selectedFeeds.includes(f)}
                    onChange={() => toggleFeed(f)}
                  />
                  {f}
                </label>
              ))}
              {feedNames.length === 0 && (
                <span className="text-xs text-tertiary">
                  No feeds configured
                </span>
              )}
            </div>
          </div>
          <div className="grid grid-cols-2 gap-3">
            <div>
              <label className={labelCls}>Category</label>
              <input
                className={inputCls}
                value={category}
                onChange={(e) => setCategory(e.target.value)}
                placeholder="Optional"
              />
            </div>
            <div>
              <label className={labelCls}>Priority</label>
              <select
                className={inputCls}
                value={priority}
                onChange={(e) => setPriority(Number(e.target.value))}
              >
                <option value={0}>Low</option>
                <option value={1}>Normal</option>
                <option value={2}>High</option>
                <option value={3}>Force</option>
              </select>
            </div>
          </div>
          <label className="flex items-center gap-1.5 text-sm">
            <input
              type="checkbox"
              checked={enabled}
              onChange={(e) => setEnabled(e.target.checked)}
            />
            Enabled
          </label>
          <label className="flex items-center gap-1.5 text-sm">
            <input
              type="checkbox"
              checked={trackEpisodes}
              onChange={(e) => setTrackEpisodes(e.target.checked)}
            />
            Skip episodes already downloaded
          </label>
          {rule && (
            <div>
              <label className={labelCls}>Matched episodes</label>
              {episodesError ? (
                <div className={errorCls} role="alert">
                  {episodesError}
                </div>
              ) : episodes === null ? (
                <span className="text-xs text-tertiary">Loading…</span>
              ) : episodes.length === 0 ? (
                <span className="text-xs text-tertiary">
                  No episodes matched yet
                </span>
              ) : (
                <ul className="max-h-40 overflow-y-auto text-xs divide-y divide-divider border border-divider rounded">
                  {episodes.map((ep, i) => (
                    <li
                      key={`${ep.matched_at}-${i}`}
                      className="flex gap-2 px-2 py-1"
                    >
                      <span className="font-mono shrink-0">
                        {episodeMarker(ep)}
                      </span>
                      <span className="truncate flex-1" title={ep.title}>
                        {ep.title}
                      </span>
                      <span className="text-tertiary shrink-0">
                        {matchedDate(ep.matched_at)}
                      </span>
                      {ep.torrent_id !== null && (
                        <span className="text-tertiary shrink-0">
                          #{ep.torrent_id}
                        </span>
                      )}
                    </li>
                  ))}
                </ul>
              )}
            </div>
          )}
        </div>
        <div className="flex justify-end gap-2 px-4 py-3 border-t border-divider">
          <button
            onClick={onClose}
            className="px-3 py-1.5 text-sm text-secondary hover:text-text rounded border border-divider cursor-pointer"
          >
            Cancel
          </button>
          <button
            onClick={handleSave}
            disabled={saving}
            className="px-3 py-1.5 text-sm text-white bg-primary hover:bg-primary/90 rounded disabled:opacity-50 cursor-pointer"
          >
            {saving ? "Saving..." : "Save"}
          </button>
        </div>
      </div>
    </div>
  );
};

// ---------------------------------------------------------------------------
// Series Modal (FlexGet-style show / quality / release group tracker)
// ---------------------------------------------------------------------------

const QUALITY_PRESETS = ["2160p", "1080p", "720p", "480p", "WEB-DL", "BluRay", "HDTV"];

const SeriesModal: React.FC<{
  isOpen: boolean;
  onClose: () => void;
  series?: RssSeries | null;
  prefill?: RssSeriesPrefill | null;
  feedNames: string[];
  existingSeries: RssSeries[];
  onSaved: () => void;
}> = ({ isOpen, onClose, series, prefill, feedNames, existingSeries, onSaved }) => {
  const API = useContext(APIContext);
  const [name, setName] = useState("");
  const [quality, setQuality] = useState("");
  const [releaseGroup, setReleaseGroup] = useState("");
  const [selectedFeeds, setSelectedFeeds] = useState<string[]>([]);
  const [category, setCategory] = useState("");
  const [destinationPath, setDestinationPath] = useState("");
  const [serverDefaultPath, setServerDefaultPath] = useState("");
  const [dirSuggestions, setDirSuggestions] = useState<string[]>([]);
  const dirCacheRef = useRef<Map<string, string[]>>(new Map());
  const inFlightDirRef = useRef<Set<string>>(new Set());
  const defaultPathRef = useRef("");
  const [enabled, setEnabled] = useState(true);
  const [episodes, setEpisodes] = useState<RssRuleEpisode[] | null>(null);
  const [episodesError, setEpisodesError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const remembered = useMemo(
    () => (isOpen ? loadSeriesDefaults() : { quality: "", releaseGroup: "", destinationPath: "" }),
    [isOpen],
  );
  const qualitySuggestions = useMemo(
    () =>
      collectSeriesSuggestions(
        [remembered.quality, ...existingSeries.map((s) => s.quality)],
        QUALITY_PRESETS,
      ),
    [existingSeries, remembered.quality],
  );
  const groupSuggestions = useMemo(
    () =>
      collectSeriesSuggestions([
        remembered.releaseGroup,
        ...existingSeries.map((s) => s.release_group),
      ]),
    [existingSeries, remembered.releaseGroup],
  );
  const destinationSuggestions = useMemo(
    () =>
      collectSeriesSuggestions([
        remembered.destinationPath,
        ...dirSuggestions,
        serverDefaultPath,
        ...existingSeries.map((s) => s.destination_path),
      ]),
    [dirSuggestions, existingSeries, remembered.destinationPath, serverDefaultPath],
  );

  useEffect(() => {
    setEpisodes(null);
    setEpisodesError(null);
    if (!series || !isOpen) return;
    let cancelled = false;
    RssAPI.getSeriesEpisodes(series.id)
      .then((list) => {
        if (!cancelled) setEpisodes(list);
      })
      .catch((e: any) => {
        if (!cancelled)
          setEpisodesError(e?.text || e?.message || "Failed to load episodes");
      });
    return () => {
      cancelled = true;
    };
  }, [series, isOpen]);

  useEffect(() => {
    if (!isOpen) return;
    if (series) {
      setName(series.name);
      setQuality(series.quality ?? "");
      setReleaseGroup(series.release_group ?? "");
      setSelectedFeeds(series.feed_names);
      setCategory(series.category ?? "");
      setDestinationPath(series.destination_path ?? "");
      setEnabled(series.enabled);
    } else if (prefill) {
      const defaults = loadSeriesDefaults();
      setName(prefill.name);
      setQuality(prefill.quality || defaults.quality);
      setReleaseGroup(prefill.releaseGroup || defaults.releaseGroup);
      setSelectedFeeds(prefill.feedNames);
      setCategory(prefill.category);
      setDestinationPath(defaults.destinationPath);
      setEnabled(true);
    } else {
      const defaults = loadSeriesDefaults();
      setName("");
      setQuality(defaults.quality);
      setReleaseGroup(defaults.releaseGroup);
      setSelectedFeeds([]);
      setCategory("");
      setDestinationPath("");
      setEnabled(true);
    }
    const cachedDefault = defaultPathRef.current;
    const cachedDefaultDirs = cachedDefault
      ? dirCacheRef.current.get(cachedDefault)
      : undefined;
    setServerDefaultPath(cachedDefault ? formatDirSuggestion(cachedDefault) : "");
    setDirSuggestions(cachedDefaultDirs ?? []);
    setError(null);

    if (cachedDefaultDirs !== undefined || inFlightDirRef.current.has("")) {
      return;
    }

    let cancelled = false;
    inFlightDirRef.current.add("");
    API.browseDirectory()
      .then((res) => {
        const formattedCurrent = formatDirSuggestion(res.current);
        const childDirs = res.entries
          .filter((entry) => entry.is_dir)
          .map((entry) => formatDirSuggestion(entry.path));
        defaultPathRef.current = res.current;
        dirCacheRef.current.set(res.current, childDirs);
        if (cancelled) return;
        setServerDefaultPath(formattedCurrent);
        setDirSuggestions(childDirs);
      })
      .catch(() => {
        // Leave destination path and suggestions unchanged if server browse fails.
      })
      .finally(() => {
        inFlightDirRef.current.delete("");
      });
    return () => {
      cancelled = true;
    };
  }, [API, series, prefill, isOpen]);

  const queryDir = parentDirForAutocomplete(destinationPath);
  useEffect(() => {
    if (!isOpen || !queryDir) return;
    const cached = dirCacheRef.current.get(queryDir);
    if (cached !== undefined) {
      setDirSuggestions(cached);
      return;
    }
    if (inFlightDirRef.current.has(queryDir)) return;
    let cancelled = false;
    const timer = window.setTimeout(() => {
      if (inFlightDirRef.current.has(queryDir)) return;
      inFlightDirRef.current.add(queryDir);
      API.browseDirectory(queryDir)
        .then((res) => {
          const childDirs = res.entries
            .filter((entry) => entry.is_dir)
            .map((entry) => formatDirSuggestion(entry.path));
          dirCacheRef.current.set(queryDir, childDirs);
          dirCacheRef.current.set(res.current, childDirs);
          if (!cancelled) setDirSuggestions(childDirs);
        })
        .catch(() => {
          // Cache failed lookups as empty to avoid retrying on repeated edits/focus.
          dirCacheRef.current.set(queryDir, []);
          if (!cancelled) setDirSuggestions([]);
        })
        .finally(() => {
          inFlightDirRef.current.delete(queryDir);
        });
    }, 200);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [API, isOpen, queryDir]);

  if (!isOpen) return null;

  const toggleFeed = (feed: string) => {
    setSelectedFeeds((prev) =>
      prev.includes(feed) ? prev.filter((f) => f !== feed) : [...prev, feed],
    );
  };

  // A series whose feeds were all deleted is disabled but still names one:
  // show it, because no selection means every feed.
  const feedChoices = [
    ...new Set([...feedNames, ...(series?.feed_names ?? [])]),
  ];

  const parsedNames = series ? [] : parseSeriesNames(name);

  const handleSave = async () => {
    const trimmedQuality = quality.trim();
    const trimmedGroup = releaseGroup.trim();
    const trimmedDest = destinationPath.trim();
    const sharedBody = {
      quality: trimmedQuality || null,
      release_group: trimmedGroup || null,
      feed_names: selectedFeeds,
      category: category.trim() || null,
      destination_path: trimmedDest || null,
      enabled,
    };

    if (series) {
      const trimmedName = name.trim();
      if (!trimmedName) {
        setError("Show name is required");
        return;
      }
      setSaving(true);
      setError(null);
      try {
        await RssAPI.updateSeries(series.id, {
          ...sharedBody,
          name: trimmedName,
        });
        saveSeriesDefaults({
          quality: trimmedQuality,
          releaseGroup: trimmedGroup,
          destinationPath: trimmedDest,
        });
        onSaved();
        onClose();
      } catch (e: any) {
        setError(e?.text || e?.message || "Failed to save series");
      } finally {
        setSaving(false);
      }
      return;
    }

    if (parsedNames.length === 0) {
      setError("Show name is required");
      return;
    }
    setSaving(true);
    setError(null);
    let addedCount = 0;
    const failedNames: string[] = [];
    const failures: string[] = [];
    for (const showName of parsedNames) {
      try {
        await RssAPI.addSeries({
          ...sharedBody,
          name: showName,
        });
        addedCount++;
      } catch (e: any) {
        failedNames.push(showName);
        failures.push(
          `${showName}: ${e?.text || e?.message || "Failed to save series"}`,
        );
      }
    }
    setSaving(false);
    if (addedCount > 0) {
      saveSeriesDefaults({
        quality: trimmedQuality,
        releaseGroup: trimmedGroup,
        destinationPath: trimmedDest,
      });
      onSaved();
    }
    if (failures.length > 0) {
      if (parsedNames.length === 1) {
        setError(failures[0].replace(/^[^:]+:\s*/, ""));
      } else {
        setName(failedNames.join(", "));
        setError(
          `Added ${addedCount} series; ${failures.length} failed:\n${failures.join("\n")}`,
        );
      }
      return;
    }
    onClose();
  };

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/50">
      <div className="bg-surface-raised rounded-lg shadow-xl w-full max-w-md mx-4">
        <div className="px-4 py-3 border-b border-divider">
          <h2 className="text-base font-semibold">
            {series ? "Edit Series" : "Add Series"}
          </h2>
        </div>
        <div className="px-4 py-3 space-y-3">
          {error && (
            <div className={`${errorCls} whitespace-pre-line`} role="alert">
              {error}
            </div>
          )}
          <div>
            <label htmlFor="rss-series-name" className={labelCls}>
              Show Name
            </label>
            <input
              id="rss-series-name"
              className={inputCls}
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder={series ? undefined : "e.g. Show One, Show Two"}
            />
            {!series && (
              <p className="text-[11px] text-tertiary mt-1">
                Separate multiple show names with commas to add them in batch.
              </p>
            )}
          </div>
          <div className="grid grid-cols-2 gap-3">
            <div>
              <label className={labelCls}>Quality</label>
              <input
                className={inputCls}
                list="rss-quality-presets"
                value={quality}
                onChange={(e) => setQuality(e.target.value)}
                placeholder="Any (e.g. 1080p)"
              />
              <datalist id="rss-quality-presets">
                {qualitySuggestions.map((preset) => (
                  <option key={preset} value={preset} />
                ))}
              </datalist>
            </div>
            <div>
              <label className={labelCls}>Release Group</label>
              <input
                className={inputCls}
                list="rss-group-presets"
                value={releaseGroup}
                onChange={(e) => setReleaseGroup(e.target.value)}
                placeholder="Any (e.g. FLUX)"
              />
              <datalist id="rss-group-presets">
                {groupSuggestions.map((preset) => (
                  <option key={preset} value={preset} />
                ))}
              </datalist>
            </div>
          </div>
          <div>
            <label className={labelCls}>Feeds (optional — empty matches all)</label>
            <div className="flex flex-wrap gap-1.5">
              {feedChoices.map((f) => (
                <label
                  key={f}
                  className="flex items-center gap-1 text-xs bg-surface px-2 py-1 rounded border border-divider"
                >
                  <input
                    type="checkbox"
                    checked={selectedFeeds.includes(f)}
                    onChange={() => toggleFeed(f)}
                  />
                  {f}
                </label>
              ))}
              {feedChoices.length === 0 && (
                <span className="text-xs text-tertiary">
                  All feeds (none configured yet)
                </span>
              )}
            </div>
          </div>
          <div>
            <label className={labelCls}>Category</label>
            <input
              className={inputCls}
              value={category}
              onChange={(e) => setCategory(e.target.value)}
              placeholder="Optional"
            />
          </div>
          <div>
            <label htmlFor="rss-series-destination-path" className={labelCls}>
              Destination Path
            </label>
            <input
              id="rss-series-destination-path"
              className={`${inputCls} font-mono text-sm`}
              list="rss-destination-presets"
              value={destinationPath}
              onChange={(e) => setDestinationPath(e.target.value)}
              placeholder="e.g. /path/to/tv/{show}/season {season}/"
            />
            <datalist id="rss-destination-presets">
              {destinationSuggestions.map((preset) => (
                <option key={preset} value={preset} />
              ))}
            </datalist>
            <p className="text-[11px] text-tertiary mt-1">
              Optional. Leave empty for the default folder. Supports{" "}
              <code>{"{show}"}</code>, <code>{"{season}"}</code> (e.g. 1), and{" "}
              <code>{"{season_padded}"}</code> (e.g. 01). Unknown placeholders
              are left as-is.
            </p>
          </div>
          <label className="flex items-center gap-1.5 text-sm">
            <input
              type="checkbox"
              checked={enabled}
              onChange={(e) => setEnabled(e.target.checked)}
            />
            Enabled
          </label>
          {series && (
            <div>
              <label className={labelCls}>Tracked episodes</label>
              {episodesError ? (
                <div className={errorCls} role="alert">
                  {episodesError}
                </div>
              ) : episodes === null ? (
                <span className="text-xs text-tertiary">Loading…</span>
              ) : episodes.length === 0 ? (
                <span className="text-xs text-tertiary">
                  No episodes matched yet
                </span>
              ) : (
                <ul className="max-h-40 overflow-y-auto text-xs divide-y divide-divider border border-divider rounded">
                  {episodes.map((ep, i) => (
                    <li
                      key={`${ep.matched_at}-${i}`}
                      className="flex gap-2 px-2 py-1"
                    >
                      <span className="font-mono shrink-0">
                        {episodeMarker(ep)}
                      </span>
                      <span className="truncate flex-1" title={ep.title}>
                        {ep.title}
                      </span>
                      <span className="text-tertiary shrink-0">
                        {matchedDate(ep.matched_at)}
                      </span>
                      {ep.torrent_id !== null && (
                        <span className="text-tertiary shrink-0">
                          #{ep.torrent_id}
                        </span>
                      )}
                    </li>
                  ))}
                </ul>
              )}
            </div>
          )}
        </div>
        <div className="flex justify-end gap-2 px-4 py-3 border-t border-divider">
          <button
            onClick={onClose}
            className="px-3 py-1.5 text-sm text-secondary hover:text-text rounded border border-divider cursor-pointer"
          >
            Cancel
          </button>
          <button
            onClick={handleSave}
            disabled={saving}
            className="px-3 py-1.5 text-sm text-white bg-primary hover:bg-primary/90 rounded disabled:opacity-50 cursor-pointer"
          >
            {saving
              ? "Saving..."
              : !series && parsedNames.length > 1
                ? `Save (${parsedNames.length})`
                : "Save"}
          </button>
        </div>
      </div>
    </div>
  );
};

// ---------------------------------------------------------------------------
// Import Series Modal (FlexGet YAML config importer)
// ---------------------------------------------------------------------------

const ImportSeriesModal: React.FC<{
  isOpen: boolean;
  onClose: () => void;
  feedNames: string[];
  existingSeries: RssSeries[];
  onSaved: () => void;
}> = ({ isOpen, onClose, feedNames, existingSeries, onSaved }) => {
  const [yamlText, setYamlText] = useState("");
  const [selectedFeeds, setSelectedFeeds] = useState<string[]>([]);
  const [defaultQuality, setDefaultQuality] = useState("");
  const [defaultGroup, setDefaultGroup] = useState("");
  const [defaultCategory, setDefaultCategory] = useState("");
  const [defaultDestPath, setDefaultDestPath] = useState("");
  const [selectedNames, setSelectedNames] = useState<Set<string>>(new Set());
  const [importing, setImporting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [fileName, setFileName] = useState<string | null>(null);
  const fileInputRef = useRef<HTMLInputElement | null>(null);

  const existingNames = useMemo(
    () => new Set(existingSeries.map((s) => s.name.trim().toLowerCase())),
    [existingSeries],
  );

  const parsed = useMemo(() => parseFlexgetSeriesYaml(yamlText), [yamlText]);

  useEffect(() => {
    if (!isOpen) return;
    setYamlText("");
    setFileName(null);
    setSelectedFeeds([]);
    setDefaultQuality("");
    setDefaultGroup("");
    setDefaultCategory("");
    setDefaultDestPath("");
    setSelectedNames(new Set());
    setError(null);
    setImporting(false);
  }, [isOpen]);

  // A poll supplies a new series array every 30 seconds. Only a new
  // document should select shows the user has already unchecked.
  const previousEntries = useRef<typeof parsed.entries | null>(null);
  useEffect(() => {
    if (!isOpen) {
      previousEntries.current = null;
      return;
    }
    const reset = previousEntries.current !== parsed.entries;
    previousEntries.current = parsed.entries;
    setSelectedNames((current) => {
      const next = new Set<string>();
      for (const entry of parsed.entries) {
        const key = entry.name.toLowerCase();
        if (!existingNames.has(key) && (reset || current.has(key))) next.add(key);
      }
      return next;
    });
  }, [isOpen, parsed.entries, existingNames]);

  if (!isOpen) return null;

  const toggleFeed = (feed: string) => {
    setSelectedFeeds((prev) =>
      prev.includes(feed) ? prev.filter((f) => f !== feed) : [...prev, feed],
    );
  };

  const toggleEntry = (name: string) => {
    const key = name.toLowerCase();
    setSelectedNames((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  };

  const newEntries = parsed.entries.filter(
    (entry) => !existingNames.has(entry.name.toLowerCase()),
  );

  const selectAllNew = () => {
    setSelectedNames(new Set(newEntries.map((e) => e.name.toLowerCase())));
  };

  const clearSelection = () => {
    setSelectedNames(new Set());
  };

  const handleFileChange = async (e: React.ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    if (!file) return;
    try {
      const text = await file.text();
      setYamlText(text);
      setFileName(file.name);
      setError(null);
    } catch {
      setError("Failed to read file.");
    } finally {
      e.target.value = "";
    }
  };

  const selectedEntries: FlexgetSeriesEntry[] = parsed.entries.filter((entry) =>
    selectedNames.has(entry.name.toLowerCase()),
  );

  const handleImport = async () => {
    if (selectedEntries.length === 0) {
      setError("Select at least one series to import.");
      return;
    }
    setImporting(true);
    setError(null);
    const failures: string[] = [];
    let importedCount = 0;
    const retry = new Set<string>();

    const fallbackQuality = defaultQuality.trim() || null;
    const fallbackGroup = defaultGroup.trim() || null;
    const fallbackCategory = defaultCategory.trim() || null;
    const fallbackDest = defaultDestPath.trim() || null;

    for (const entry of selectedEntries) {
      try {
        await RssAPI.addSeries({
          name: entry.name,
          quality: entry.quality ?? fallbackQuality,
          release_group: entry.release_group ?? fallbackGroup,
          feed_names: selectedFeeds,
          category: entry.category ?? fallbackCategory,
          destination_path: entry.destination_path ?? fallbackDest,
          enabled: entry.enabled,
        });
        importedCount++;
      } catch (e: unknown) {
        const msg =
          e instanceof Error
            ? e.message
            : typeof e === "object" && e !== null && "text" in e
              ? String((e as { text: unknown }).text)
              : "Failed to add series";
        retry.add(entry.name.toLowerCase());
        failures.push(`${entry.name}: ${msg}`);
      }
    }

    setSelectedNames(retry);
    setImporting(false);
    if (importedCount > 0) {
      onSaved();
    }
    if (failures.length > 0) {
      setError(
        `Imported ${importedCount} series; ${failures.length} failed:\n${failures.join("\n")}`,
      );
      return;
    }
    onClose();
  };

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/50">
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby="import-series-title"
        className="bg-surface-raised rounded-lg shadow-xl w-full max-w-lg mx-4 max-h-[90vh] flex flex-col"
      >
        <div className="px-4 py-3 border-b border-divider">
          <h2 id="import-series-title" className="text-base font-semibold">
            Import from FlexGet YAML
          </h2>
        </div>
        <fieldset disabled={importing} className="min-w-0 px-4 py-3 space-y-3 overflow-y-auto flex-1">
          {error && (
            <div className={`${errorCls} whitespace-pre-wrap`} role="alert">
              {error}
            </div>
          )}
          <div>
            <div className="flex items-center justify-between gap-2 mb-1">
              <label htmlFor="flexget-yaml-input" className={labelCls}>
                FlexGet config YAML
              </label>
              <div className="flex items-center gap-2">
                {fileName && (
                  <span className="text-[11px] text-tertiary truncate max-w-[160px]">
                    {fileName}
                  </span>
                )}
                <input
                  ref={fileInputRef}
                  type="file"
                  accept=".yml,.yaml,.txt"
                  onChange={handleFileChange}
                  className="hidden"
                  aria-label="Upload FlexGet YAML file"
                />
                <button
                  type="button"
                  onClick={() => fileInputRef.current?.click()}
                  className="px-2 py-0.5 text-xs bg-surface text-secondary border border-divider rounded hover:bg-surface-raised hover:text-text cursor-pointer focus-ring"
                >
                  Choose file…
                </button>
              </div>
            </div>
            <textarea
              id="flexget-yaml-input"
              rows={7}
              value={yamlText}
              onChange={(e) => {
                setYamlText(e.target.value);
                if (fileName) setFileName(null);
              }}
              className={`${inputCls} font-mono text-xs resize-y`}
            />
            <p className="text-[11px] text-tertiary mt-1">
              Reads <code>series:</code> blocks from top-level config,{" "}
              <code>templates:</code>, or <code>tasks:</code>.
            </p>
          </div>

          {parsed.warnings.length > 0 && (
            <div className="text-xs text-warning bg-warning-bg/10 px-2 py-1.5 rounded space-y-0.5">
              {parsed.warnings.map((w, i) => (
                <div key={i}>{w}</div>
              ))}
            </div>
          )}

          {parsed.entries.length > 0 && (
            <div>
              <div className="flex items-center justify-between mb-1">
                <span className={labelCls}>
                  Shows found ({parsed.entries.length})
                </span>
                <div className="flex items-center gap-2 text-[11px]">
                  <button
                    type="button"
                    onClick={selectAllNew}
                    className="text-primary hover:underline cursor-pointer"
                  >
                    Select new ({newEntries.length})
                  </button>
                  <button
                    type="button"
                    onClick={clearSelection}
                    className="text-secondary hover:underline cursor-pointer"
                  >
                    None
                  </button>
                </div>
              </div>
              <ul
                aria-label="Parsed FlexGet series"
                className="max-h-44 overflow-y-auto divide-y divide-divider border border-divider rounded bg-surface"
              >
                {parsed.entries.map((entry) => {
                  const key = entry.name.toLowerCase();
                  const alreadyTracked = existingNames.has(key);
                  const checked = selectedNames.has(key);
                  const details = [
                    entry.quality,
                    entry.release_group,
                    entry.category,
                    entry.destination_path,
                    !entry.enabled ? "disabled" : null,
                  ].filter(Boolean);
                  return (
                    <li
                      key={key}
                      className="flex items-start gap-2 px-2.5 py-1.5 text-xs"
                    >
                      <input
                        type="checkbox"
                        checked={checked}
                        onChange={() => toggleEntry(entry.name)}
                        className="mt-0.5"
                      />
                      <div className="min-w-0 flex-1">
                        <div className="flex items-center gap-1.5 flex-wrap">
                          <span className="font-medium truncate">
                            {entry.name}
                          </span>
                          {alreadyTracked && (
                            <span className="text-[10px] px-1.5 py-0.5 rounded bg-surface-sunken text-secondary">
                              Already tracked
                            </span>
                          )}
                        </div>
                        {details.length > 0 && (
                          <div className="text-[11px] text-tertiary truncate">
                            {details.join(" · ")}
                          </div>
                        )}
                      </div>
                    </li>
                  );
                })}
              </ul>
            </div>
          )}

          <div className="space-y-2 pt-1 border-t border-divider">
            <div className="text-xs font-medium text-secondary">
              Defaults for imported shows (only used when omitted in YAML)
            </div>
            <div className="grid grid-cols-2 gap-2">
              <div>
                <label htmlFor="import-default-quality" className={labelCls}>
                  Quality
                </label>
                <input
                  id="import-default-quality"
                  className={inputCls}
                  value={defaultQuality}
                  onChange={(e) => setDefaultQuality(e.target.value)}
                  placeholder="Any (e.g. 1080p)"
                />
              </div>
              <div>
                <label htmlFor="import-default-group" className={labelCls}>
                  Release Group
                </label>
                <input
                  id="import-default-group"
                  className={inputCls}
                  value={defaultGroup}
                  onChange={(e) => setDefaultGroup(e.target.value)}
                  placeholder="Any (e.g. FLUX)"
                />
              </div>
              <div>
                <label htmlFor="import-default-category" className={labelCls}>
                  Category
                </label>
                <input
                  id="import-default-category"
                  className={inputCls}
                  value={defaultCategory}
                  onChange={(e) => setDefaultCategory(e.target.value)}
                  placeholder="Optional"
                />
              </div>
              <div>
                <label htmlFor="import-default-dest" className={labelCls}>
                  Destination Path
                </label>
                <input
                  id="import-default-dest"
                  className={`${inputCls} font-mono text-xs`}
                  value={defaultDestPath}
                  onChange={(e) => setDefaultDestPath(e.target.value)}
                  placeholder="Optional"
                />
              </div>
            </div>
            {feedNames.length > 0 && (
              <div>
                <label className={labelCls}>
                  Feeds (optional — empty matches all)
                </label>
                <div className="flex flex-wrap gap-1.5">
                  {feedNames.map((f) => (
                    <label
                      key={f}
                      className="flex items-center gap-1 text-xs bg-surface px-2 py-1 rounded border border-divider"
                    >
                      <input
                        type="checkbox"
                        checked={selectedFeeds.includes(f)}
                        onChange={() => toggleFeed(f)}
                      />
                      {f}
                    </label>
                  ))}
                </div>
              </div>
            )}
          </div>
        </fieldset>
        <div className="flex justify-end gap-2 px-4 py-3 border-t border-divider">
          <button
            type="button"
            disabled={importing}
            onClick={onClose}
            className="px-3 py-1.5 text-sm text-secondary hover:text-text rounded border border-divider cursor-pointer focus-ring"
          >
            Cancel
          </button>
          <button
            type="button"
            onClick={handleImport}
            disabled={importing || selectedEntries.length === 0}
            className="px-3 py-1.5 text-sm text-white bg-primary hover:bg-primary/90 rounded disabled:opacity-50 cursor-pointer focus-ring"
          >
            {importing
              ? "Importing..."
              : `Import (${selectedEntries.length})`}
          </button>
        </div>
      </div>
    </div>
  );
};

// ---------------------------------------------------------------------------
// Series Matches & Catch-Up Modal
// ---------------------------------------------------------------------------

const SeriesMatchesModal: React.FC<{
  series: RssSeries | null;
  onClose: () => void;
  onEdit: (series: RssSeries) => void;
  onUpdated: () => void;
}> = ({ series, onClose, onEdit, onUpdated }) => {
  const [matches, setMatches] = useState<RssSeriesMatch[] | null>(null);
  // Kept apart, so reloading the list does not clear what an action reported.
  const [loadError, setLoadError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [catchingUp, setCatchingUp] = useState(false);
  const [downloadingId, setDownloadingId] = useState<string | null>(null);
  const [catchUpNote, setCatchUpNote] = useState<string | null>(null);

  const loadMatches = useCallback(async (seriesId: string) => {
    setLoadError(null);
    try {
      const list = await RssAPI.getSeriesMatches(seriesId);
      setMatches(list);
    } catch (e: any) {
      setLoadError(e?.text || e?.message || "Failed to load matched files");
    }
  }, []);

  useEffect(() => {
    setMatches(null);
    setCatchUpNote(null);
    setLoadError(null);
    setActionError(null);
    if (!series) return;
    void loadMatches(series.id);
  }, [series, loadMatches]);

  if (!series) return null;

  const pendingCount = matches ? countPendingCatchUpEpisodes(matches) : 0;

  const handleCatchUp = async () => {
    setCatchingUp(true);
    setActionError(null);
    setCatchUpNote(null);
    try {
      const res = await RssAPI.catchUpSeries(series.id);
      if (res.errors.length > 0) {
        setActionError(res.errors.join("; "));
      }
      setCatchUpNote(
        `Queued ${res.downloaded} episode${res.downloaded === 1 ? "" : "s"}${
          res.skipped > 0 ? ` (${res.skipped} skipped)` : ""
        }.`,
      );
      await loadMatches(series.id);
      onUpdated();
    } catch (e: any) {
      setActionError(e?.text || e?.message || "Failed to catch up");
    } finally {
      setCatchingUp(false);
    }
  };

  const handleDownloadOne = async (entry: RssSeriesMatch) => {
    setDownloadingId(entry.item.id);
    setActionError(null);
    try {
      await RssAPI.downloadItem(entry.item.id);
      await loadMatches(series.id);
      onUpdated();
    } catch (e: any) {
      setActionError(e?.text || e?.message || "Failed to download item");
    } finally {
      setDownloadingId(null);
    }
  };

  const formatDate = (s?: string | null) =>
    s ? matchedDate(s) : "-";

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/50">
      <div className="bg-surface-raised rounded-lg shadow-xl w-full max-w-2xl mx-4 flex flex-col max-h-[85vh]">
        <div className="flex items-start justify-between gap-3 px-4 py-3 border-b border-divider">
          <div className="min-w-0">
            <h2 className="text-base font-semibold truncate">{series.name}</h2>
            <p className="text-xs text-secondary truncate">
              {[
                `Quality: ${seriesQualityLabel(series)}`,
                `Group: ${seriesGroupLabel(series)}`,
                seriesFeedsLabel(series),
                series.destination_path
                  ? `Dest: ${series.destination_path}`
                  : null,
              ]
                .filter(Boolean)
                .join(" · ")}
            </p>
          </div>
          <button
            onClick={() => {
              onClose();
              onEdit(series);
            }}
            className="flex items-center gap-1 px-2 py-1 text-xs text-secondary hover:text-text rounded border border-divider cursor-pointer shrink-0"
          >
            <BsPencil className="w-3 h-3" /> Edit
          </button>
        </div>

        <div className="px-4 py-3 space-y-3 overflow-y-auto flex-1 min-h-0">
          {actionError && (
            <div className={errorCls} role="alert">
              {actionError}
            </div>
          )}
          {loadError && (
            <div className={errorCls} role="alert">
              {loadError}
            </div>
          )}

          {catchUpNote && (
            <div className="text-xs text-success bg-success-bg/15 px-3 py-2 rounded">
              {catchUpNote}
            </div>
          )}

          {matches !== null && pendingCount > 0 && (
            <div className="flex flex-col sm:flex-row sm:items-center sm:justify-between gap-2 px-3 py-2.5 rounded border border-primary/40 bg-primary/10">
              <div className="text-sm">
                Found <span className="font-semibold">{pendingCount}</span>{" "}
                pending episode{pendingCount === 1 ? "" : "s"} matching{" "}
                <span className="font-medium">{series.name}</span>. Do you want
                to catch up?
              </div>
              <button
                onClick={handleCatchUp}
                disabled={catchingUp}
                className="flex items-center justify-center gap-1.5 px-3 py-1.5 text-xs font-medium text-white bg-primary-bg hover:bg-primary-bg-hover rounded disabled:opacity-50 cursor-pointer shrink-0"
              >
                {catchingUp ? (
                  <>
                    <Spinner /> Catching up...
                  </>
                ) : (
                  <>
                    <BsDownload className="w-3.5 h-3.5" /> Catch up (
                    {pendingCount})
                  </>
                )}
              </button>
            </div>
          )}

          {matches === null && loadError ? null : matches === null ? (
            <div className="flex justify-center py-6">
              <Spinner />
            </div>
          ) : matches.length === 0 ? (
            <div className="py-6 text-center text-sm text-secondary">
              No matching files found in RSS history yet.
            </div>
          ) : (
            <ul
              aria-label={`Matched files for ${series.name}`}
              className="divide-y divide-divider border border-divider rounded"
            >
              {matches.map((entry) => {
                const isDone = entry.item.downloaded;
                const isTracked = !isDone && entry.already_tracked;
                return (
                  <li
                    key={entry.item.id}
                    className="flex items-center gap-2 px-3 py-2 text-xs hover:bg-surface/50"
                  >
                    <span className="font-mono shrink-0 text-secondary">
                      {episodeMarker(entry)}
                    </span>
                    <div className="min-w-0 flex-1">
                      <div
                        className="text-sm truncate"
                        title={entry.item.title}
                      >
                        {entry.item.title}
                      </div>
                      <div className="text-xs text-tertiary truncate">
                        {[
                          entry.item.feed_name,
                          entry.item.size_bytes > 0
                            ? formatBytes(entry.item.size_bytes)
                            : null,
                          formatDate(entry.item.published_at),
                        ]
                          .filter(Boolean)
                          .join(" · ")}
                      </div>
                    </div>
                    <div className="shrink-0 flex items-center gap-2">
                      {isDone ? (
                        <span className="flex items-center gap-1 text-success">
                          <BsCheckCircleFill className="w-3 h-3" /> Done
                        </span>
                      ) : isTracked ? (
                        <span className="text-secondary">Tracked</span>
                      ) : (
                        <>
                          <span className="text-secondary">Pending</span>
                          {entry.item.url && (
                            <button
                              onClick={() => handleDownloadOne(entry)}
                              disabled={downloadingId === entry.item.id}
                              className="p-1 text-secondary hover:text-primary rounded cursor-pointer"
                              title="Download"
                              aria-label={`Download ${entry.item.title}`}
                            >
                              {downloadingId === entry.item.id ? (
                                <Spinner />
                              ) : (
                                <BsDownload className="w-3.5 h-3.5" />
                              )}
                            </button>
                          )}
                        </>
                      )}
                    </div>
                  </li>
                );
              })}
            </ul>
          )}
        </div>

        <div className="flex justify-end gap-2 px-4 py-3 border-t border-divider">
          <button
            onClick={onClose}
            className="px-3 py-1.5 text-sm text-secondary hover:text-text rounded border border-divider cursor-pointer"
          >
            Close
          </button>
        </div>
      </div>
    </div>
  );
};

// ---------------------------------------------------------------------------
// Notification Modal (Webhook, Pushover, Pushbullet)
// ---------------------------------------------------------------------------

const NOTIFICATION_KIND_LABELS: Record<RssNotificationKind, string> = {
  webhook: "Webhook",
  pushover: "Pushover",
  pushbullet: "Pushbullet",
};

const notificationSummary = (target: RssNotificationTarget): string => {
  switch (target.kind) {
    case "webhook":
      return target.url || (target.has_url ? "Webhook URL saved" : "-");
    case "pushover":
      return target.has_pushover_user_key ? "User key saved" : "-";
    case "pushbullet":
      return target.has_pushbullet_token ? "Access token saved" : "-";
  }
};

const NotificationModal: React.FC<{
  isOpen: boolean;
  onClose: () => void;
  target?: RssNotificationTarget | null;
  onSaved: () => void;
}> = ({ isOpen, onClose, target, onSaved }) => {
  const [name, setName] = useState("");
  const [kind, setKind] = useState<RssNotificationKind>("webhook");
  const [enabled, setEnabled] = useState(true);
  const [url, setUrl] = useState("");
  const [pushoverUserKey, setPushoverUserKey] = useState("");
  const [pushoverApiToken, setPushoverApiToken] = useState("");
  const [pushbulletToken, setPushbulletToken] = useState("");
  const [includeShow, setIncludeShow] = useState(true);
  const [includeEpisode, setIncludeEpisode] = useState(true);
  const [includeQuality, setIncludeQuality] = useState(true);
  const [includeReleaseGroup, setIncludeReleaseGroup] = useState(true);
  const [includeTitle, setIncludeTitle] = useState(true);
  const [includeFeed, setIncludeFeed] = useState(true);
  const [titleTemplate, setTitleTemplate] = useState("");
  const [messageTemplate, setMessageTemplate] = useState("");
  const [webhookBodyTemplate, setWebhookBodyTemplate] = useState("");
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (target) {
      setName(target.name);
      setKind(target.kind);
      setEnabled(target.enabled);
      setUrl("");
      setPushoverUserKey("");
      setPushoverApiToken("");
      setPushbulletToken("");
      setIncludeShow(target.include_show ?? true);
      setIncludeEpisode(target.include_episode ?? true);
      setIncludeQuality(target.include_quality ?? true);
      setIncludeReleaseGroup(target.include_release_group ?? true);
      setIncludeTitle(target.include_title ?? true);
      setIncludeFeed(target.include_feed ?? true);
      setTitleTemplate(target.title_template ?? "");
      setMessageTemplate(target.message_template ?? "");
      setWebhookBodyTemplate(target.webhook_body_template ?? "");
    } else {
      setName("");
      setKind("webhook");
      setEnabled(true);
      setUrl("");
      setPushoverUserKey("");
      setPushoverApiToken("");
      setPushbulletToken("");
      setIncludeShow(true);
      setIncludeEpisode(true);
      setIncludeQuality(true);
      setIncludeReleaseGroup(true);
      setIncludeTitle(true);
      setIncludeFeed(true);
      setTitleTemplate("");
      setMessageTemplate("");
      setWebhookBodyTemplate("");
    }
    setError(null);
  }, [target, isOpen]);

  if (!isOpen) return null;

  const handleSave = async () => {
    if (!name.trim()) {
      setError("Name is required");
      return;
    }
    if (kind === "webhook") {
      if (!target?.has_url && !url.trim()) {
        setError("Webhook URL is required");
        return;
      }
      if (webhookBodyTemplate.trim()) {
        try {
          JSON.parse(webhookBodyTemplate.trim());
        } catch {
          setError("Webhook JSON payload must be valid JSON");
          return;
        }
      }
    }
    if (kind === "pushover") {
      if (!target?.has_pushover_user_key && !pushoverUserKey.trim()) {
        setError("Pushover user key is required");
        return;
      }
      if (!target?.has_pushover_api_token && !pushoverApiToken.trim()) {
        setError("Pushover API token is required");
        return;
      }
    }
    if (
      kind === "pushbullet" &&
      !target?.has_pushbullet_token &&
      !pushbulletToken.trim()
    ) {
      setError("Pushbullet access token is required");
      return;
    }

    setSaving(true);
    setError(null);
    try {
      const body = {
        name: name.trim(),
        kind,
        enabled,
        url: kind === "webhook" && url.trim() ? url.trim() : null,
        pushover_user_key:
          kind === "pushover" && pushoverUserKey.trim()
            ? pushoverUserKey.trim()
            : null,
        pushover_api_token:
          kind === "pushover" && pushoverApiToken.trim()
            ? pushoverApiToken.trim()
            : null,
        pushbullet_token:
          kind === "pushbullet" && pushbulletToken.trim()
            ? pushbulletToken.trim()
            : null,
        include_show: includeShow,
        include_episode: includeEpisode,
        include_quality: includeQuality,
        include_release_group: includeReleaseGroup,
        include_title: includeTitle,
        include_feed: includeFeed,
        title_template:
          kind !== "webhook" ? titleTemplate.trim() || null : null,
        message_template:
          kind !== "webhook" ? messageTemplate.trim() || null : null,
        webhook_body_template:
          kind === "webhook" ? webhookBodyTemplate.trim() || null : null,
      };
      if (target) {
        await RssAPI.updateNotification(target.id, body);
      } else {
        await RssAPI.addNotification(body);
      }
      onSaved();
      onClose();
    } catch (e: any) {
      setError(e?.text || e?.message || "Failed to save notification target");
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/50">
      <div className="bg-surface-raised rounded-lg shadow-xl w-full max-w-lg mx-4 flex flex-col max-h-[85vh]">
        <div className="px-4 py-3 border-b border-divider">
          <h2 className="text-base font-semibold">
            {target ? "Edit Notification" : "Add Notification"}
          </h2>
        </div>
        <div className="px-4 py-3 space-y-3 overflow-y-auto flex-1 min-h-0">
          {error && (
            <div className={errorCls} role="alert">
              {error}
            </div>
          )}
          <div>
            <label className={labelCls}>Name</label>
            <input
              className={inputCls}
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder="e.g. My Phone"
            />
          </div>
          <div>
            <label className={labelCls}>Provider</label>
            <select
              className={inputCls}
              value={kind}
              onChange={(e) => setKind(e.target.value as RssNotificationKind)}
            >
              <option value="webhook">Webhook (JSON POST)</option>
              <option value="pushover">Pushover</option>
              <option value="pushbullet">Pushbullet</option>
            </select>
          </div>
          {kind === "webhook" && (
            <div>
              <label className={labelCls}>Webhook URL</label>
              <input
                className={inputCls}
                value={url}
                onChange={(e) => setUrl(e.target.value)}
                placeholder={
                  target?.has_url
                    ? "Saved (leave blank to keep)"
                    : "https://example.com/hooks/rss"
                }
              />
            </div>
          )}
          {kind === "pushover" && (
            <>
              <div>
                <label className={labelCls}>User Key</label>
                <input
                  className={inputCls}
                  value={pushoverUserKey}
                  onChange={(e) => setPushoverUserKey(e.target.value)}
                  placeholder={
                    target?.has_pushover_user_key
                      ? "Saved (leave blank to keep)"
                      : "Pushover user or group key"
                  }
                />
              </div>
              <div>
                <label className={labelCls}>API Token</label>
                <input
                  type="password"
                  className={inputCls}
                  value={pushoverApiToken}
                  onChange={(e) => setPushoverApiToken(e.target.value)}
                  placeholder={
                    target?.has_pushover_api_token
                      ? "Saved (leave blank to keep)"
                      : "Pushover application API token"
                  }
                />
              </div>
            </>
          )}
          {kind === "pushbullet" && (
            <div>
              <label className={labelCls}>Access Token</label>
              <input
                type="password"
                className={inputCls}
                value={pushbulletToken}
                onChange={(e) => setPushbulletToken(e.target.value)}
                placeholder={
                  target?.has_pushbullet_token
                    ? "Saved (leave blank to keep)"
                    : "Pushbullet access token"
                }
              />
            </div>
          )}
          <div>
            <label className={labelCls}>Include fields</label>
            <div className="grid grid-cols-2 gap-1.5 text-sm">
              <label className="flex items-center gap-1.5">
                <input
                  type="checkbox"
                  checked={includeShow}
                  onChange={(e) => setIncludeShow(e.target.checked)}
                />
                Show name
              </label>
              <label className="flex items-center gap-1.5">
                <input
                  type="checkbox"
                  checked={includeEpisode}
                  onChange={(e) => setIncludeEpisode(e.target.checked)}
                />
                Episode (e.g. S01E02)
              </label>
              <label className="flex items-center gap-1.5">
                <input
                  type="checkbox"
                  checked={includeQuality}
                  onChange={(e) => setIncludeQuality(e.target.checked)}
                />
                Quality
              </label>
              <label className="flex items-center gap-1.5">
                <input
                  type="checkbox"
                  checked={includeReleaseGroup}
                  onChange={(e) => setIncludeReleaseGroup(e.target.checked)}
                />
                Release group
              </label>
              <label className="flex items-center gap-1.5">
                <input
                  type="checkbox"
                  checked={includeTitle}
                  onChange={(e) => setIncludeTitle(e.target.checked)}
                />
                Title
              </label>
              <label className="flex items-center gap-1.5">
                <input
                  type="checkbox"
                  checked={includeFeed}
                  onChange={(e) => setIncludeFeed(e.target.checked)}
                />
                Feed name
              </label>
            </div>
          </div>
          {kind === "webhook" ? (
            <div>
              <label className={labelCls}>
                Custom Webhook JSON payload (optional)
              </label>
              <textarea
                className={`${inputCls} font-mono text-xs h-28 resize-y`}
                value={webhookBodyTemplate}
                onChange={(e) => setWebhookBodyTemplate(e.target.value)}
                placeholder='{"content": "{show} {episode} [{quality}, {group}] - {title}"}'
              />
            </div>
          ) : (
            <>
              <div>
                <label className={labelCls}>
                  Title template (optional)
                </label>
                <input
                  className={inputCls}
                  value={titleTemplate}
                  onChange={(e) => setTitleTemplate(e.target.value)}
                  placeholder="{show} {episode}"
                />
              </div>
              <div>
                <label className={labelCls}>
                  Message template (optional)
                </label>
                <input
                  className={inputCls}
                  value={messageTemplate}
                  onChange={(e) => setMessageTemplate(e.target.value)}
                  placeholder="{title} [{quality}, {group}] (feed: {feed})"
                />
              </div>
            </>
          )}
          <p className="text-xs text-tertiary">
            Placeholders: <code>{"{show}"}</code>, <code>{"{episode}"}</code>,{" "}
            <code>{"{season}"}</code>, <code>{"{episode_num}"}</code>,{" "}
            <code>{"{quality}"}</code>, <code>{"{group}"}</code>,{" "}
            <code>{"{title}"}</code>, <code>{"{feed}"}</code>,{" "}
            <code>{"{category}"}</code>, <code>{"{event}"}</code>,{" "}
            <code>{"{torrent_id}"}</code>
          </p>
          <label className="flex items-center gap-1.5 text-sm">
            <input
              type="checkbox"
              checked={enabled}
              onChange={(e) => setEnabled(e.target.checked)}
            />
            Enabled
          </label>
        </div>
        <div className="flex justify-end gap-2 px-4 py-3 border-t border-divider">
          <button
            onClick={onClose}
            className="px-3 py-1.5 text-sm text-secondary hover:text-text rounded border border-divider cursor-pointer"
          >
            Cancel
          </button>
          <button
            onClick={handleSave}
            disabled={saving}
            className="px-3 py-1.5 text-sm text-white bg-primary hover:bg-primary/90 rounded disabled:opacity-50 cursor-pointer"
          >
            {saving ? "Saving..." : "Save"}
          </button>
        </div>
      </div>
    </div>
  );
};

// ---------------------------------------------------------------------------
// Main RSS Page
// ---------------------------------------------------------------------------

type RssTab = "items" | "feeds" | "rules" | "series" | "notifications";

export const RSSPage: React.FC = () => {
  const feeds = useRssStore((s) => s.feeds);
  const setFeeds = useRssStore((s) => s.setFeeds);
  const items = useRssStore((s) => s.items);
  const setItems = useRssStore((s) => s.setItems);
  const rules = useRssStore((s) => s.rules);
  const setRules = useRssStore((s) => s.setRules);
  const series = useRssStore((s) => s.series);
  const setSeries = useRssStore((s) => s.setSeries);
  const notifications = useRssStore((s) => s.notifications);
  const setNotifications = useRssStore((s) => s.setNotifications);
  const selectedFeedFilter = useRssStore((s) => s.selectedFeedFilter);
  const setSelectedFeedFilter = useRssStore((s) => s.setSelectedFeedFilter);
  const itemsSortColumn = useRssStore((s) => s.itemsSortColumn);
  const itemsSortDirection = useRssStore((s) => s.itemsSortDirection);
  const setItemsSort = useRssStore((s) => s.setItemsSort);
  const searchQuery = useRssStore((s) => s.searchQuery);
  const setSearchQuery = useRssStore((s) => s.setSearchQuery);
  const loading = useRssStore((s) => s.loading);
  const setLoading = useRssStore((s) => s.setLoading);
  const setCloseableError = useErrorStore((s) => s.setCloseableError);

  const [tab, setTab] = useState<RssTab>("items");
  const [loadedOnce, setLoadedOnce] = useState(false);
  const [localSearch, setLocalSearch] = useState(searchQuery);
  const [feedModalOpen, setFeedModalOpen] = useState(false);
  const [editingFeed, setEditingFeed] = useState<RssFeedConfig | null>(null);
  const [ruleModalOpen, setRuleModalOpen] = useState(false);
  const [editingRule, setEditingRule] = useState<RssRule | null>(null);
  const [seriesModalOpen, setSeriesModalOpen] = useState(false);
  const [seriesPrefill, setSeriesPrefill] = useState<RssSeriesPrefill | null>(
    null,
  );
  const [importSeriesModalOpen, setImportSeriesModalOpen] = useState(false);
  const [editingSeries, setEditingSeries] = useState<RssSeries | null>(null);
  const [viewingSeries, setViewingSeries] = useState<RssSeries | null>(null);
  const [notificationModalOpen, setNotificationModalOpen] = useState(false);
  const [editingNotification, setEditingNotification] =
    useState<RssNotificationTarget | null>(null);
  const [testingNotificationId, setTestingNotificationId] = useState<
    string | null
  >(null);
  const [downloadingId, setDownloadingId] = useState<string | null>(null);

  // Debounced search matching Toolbar / ActionBar behavior
  // eslint-disable-next-line react-hooks/exhaustive-deps
  const debouncedSetSearch = useCallback(
    debounce((value: string) => setSearchQuery(value), 150),
    [setSearchQuery],
  );

  useEffect(() => {
    return () => {
      debouncedSetSearch.cancel();
    };
  }, [debouncedSetSearch]);

  const handleSearchChange = (e: React.ChangeEvent<HTMLInputElement>) => {
    const value = e.target.value;
    setLocalSearch(value);
    debouncedSetSearch(value);
  };

  const clearSearch = () => {
    debouncedSetSearch.cancel();
    setLocalSearch("");
    setSearchQuery("");
  };

  const loadAll = useCallback(async () => {
    setLoading(true);
    try {
      const [feedsRes, itemsRes, rulesRes, seriesRes, notifRes] =
        await Promise.all([
          RssAPI.getFeeds(),
          RssAPI.getItems(selectedFeedFilter ?? undefined),
          RssAPI.getRules(),
          RssAPI.getSeries(),
          RssAPI.getNotifications(),
        ]);
      setFeeds(feedsRes);
      setItems(itemsRes);
      setRules(rulesRes);
      setSeries(seriesRes);
      setNotifications(notifRes);
    } catch (e: any) {
      setCloseableError({
        text: "Error loading RSS data",
        details: e as ErrorDetails,
      });
    } finally {
      setLoading(false);
      setLoadedOnce(true);
    }
  }, [selectedFeedFilter]);

  useEffect(() => {
    loadAll();
    const interval = setInterval(loadAll, 30000);
    return () => clearInterval(interval);
  }, [loadAll]);

  const handleDeleteFeed = async (name: string) => {
    try {
      await RssAPI.deleteFeed(name);
      loadAll();
    } catch (e: any) {
      setCloseableError({ text: "Error deleting feed", details: e });
    }
  };

  const handleDeleteRule = async (id: string) => {
    try {
      await RssAPI.deleteRule(id);
      loadAll();
    } catch (e: any) {
      setCloseableError({ text: "Error deleting rule", details: e });
    }
  };

  const handleDeleteSeries = async (id: string) => {
    try {
      await RssAPI.deleteSeries(id);
      loadAll();
    } catch (e: any) {
      setCloseableError({ text: "Error deleting series", details: e });
    }
  };

  const handleDeleteNotification = async (id: string) => {
    try {
      await RssAPI.deleteNotification(id);
      loadAll();
    } catch (e: any) {
      setCloseableError({ text: "Error deleting notification", details: e });
    }
  };

  const handleTestNotification = async (id: string) => {
    setTestingNotificationId(id);
    try {
      await RssAPI.testNotification(id);
    } catch (e: any) {
      setCloseableError({ text: "Error sending test notification", details: e });
    } finally {
      setTestingNotificationId(null);
    }
  };

  const handleDownload = async (item: RssItem) => {
    setDownloadingId(item.id);
    try {
      await RssAPI.downloadItem(item.id);
      loadAll();
    } catch (e: any) {
      setCloseableError({ text: "Error downloading item", details: e });
    } finally {
      setDownloadingId(null);
    }
  };

  const feedNames = useMemo(() => feeds.map((f) => f.name), [feeds]);
  const enabledFeedNames = useMemo(
    () => feeds.filter((f) => f.enabled).map((f) => f.name),
    [feeds],
  );

  useEffect(() => {
    if (
      selectedFeedFilter &&
      feeds.length > 0 &&
      !enabledFeedNames.includes(selectedFeedFilter)
    ) {
      setSelectedFeedFilter(null);
    }
  }, [enabledFeedNames, feeds.length, selectedFeedFilter, setSelectedFeedFilter]);

  const hasSearch = searchQuery.trim().length > 0;
  const filteredItems = useMemo(
    () => items.filter((item) => matchesRssItemSearch(item, searchQuery)),
    [items, searchQuery],
  );
  const itemSearchWarnings = useMemo(
    () => getRssItemSearchWarnings(searchQuery),
    [searchQuery],
  );
  const filteredFeeds = useMemo(
    () => feeds.filter((feed) => matchesRssFeedSearch(feed, searchQuery)),
    [feeds, searchQuery],
  );
  const filteredRules = useMemo(
    () => rules.filter((rule) => matchesRssRuleSearch(rule, searchQuery)),
    [rules, searchQuery],
  );
  const filteredSeries = useMemo(
    () => series.filter((entry) => matchesRssSeriesSearch(entry, searchQuery)),
    [series, searchQuery],
  );
  const filteredNotifications = useMemo(
    () =>
      notifications.filter((target) =>
        matchesRssNotificationSearch(
          target,
          notificationSummary(target),
          searchQuery,
        ),
      ),
    [notifications, searchQuery],
  );

  const sortedItems = useMemo(
    () => sortRssItems(filteredItems, itemsSortColumn, itemsSortDirection),
    [filteredItems, itemsSortColumn, itemsSortDirection],
  );

  const handleItemSort = useCallback(
    (column: RssItemSortColumn) => {
      const next = nextSort(
        { column: itemsSortColumn, direction: itemsSortDirection },
        column,
      );
      setItemsSort(next.column, next.direction);
    },
    [itemsSortColumn, itemsSortDirection, setItemsSort],
  );

  const itemSortHeader = (column: RssItemSortColumn, extraCls = "") => (
    <th
      aria-sort={
        itemsSortColumn !== column
          ? "none"
          : itemsSortDirection === "asc"
            ? "ascending"
            : "descending"
      }
      className={`${thCls} select-none ${extraCls}`}
    >
      <button
        type="button"
        onClick={() => handleItemSort(column)}
        className="flex w-full items-center gap-0.5 uppercase tracking-wider rounded focus-ring cursor-pointer hover:text-text"
      >
        {RSS_ITEM_SORT_LABELS[column]}
        <SortIcon
          column={column}
          sortColumn={itemsSortColumn}
          sortDirection={itemsSortDirection}
        />
      </button>
    </th>
  );

  const formatDate = (s?: string | null) => {
    if (!s) return "-";
    const d = new Date(s);
    return d.toLocaleString(undefined, {
      month: "short",
      day: "numeric",
      hour: "2-digit",
      minute: "2-digit",
    });
  };

  const tabCls = (t: RssTab) =>
    `px-3 py-1.5 text-sm font-medium border-b-2 cursor-pointer transition-colors focus-ring ${
      tab === t
        ? "border-primary text-primary"
        : "border-transparent text-secondary hover:text-text hover:border-divider"
    }`;

  const btnSmCls =
    "p-1 text-secondary hover:text-primary rounded cursor-pointer transition-colors focus-ring touch-target";
  const thCls =
    "px-2 py-1.5 text-left text-xs font-medium text-secondary uppercase tracking-wider";
  const tdCls = "px-2 py-1.5 text-sm whitespace-nowrap";

  const emptyCls = "px-4 py-8 text-center text-secondary text-sm";
  const itemsEmpty = hasSearch
    ? "No RSS items match your filter."
    : "No RSS items found. Add a feed to get started.";
  const feedsEmpty = hasSearch
    ? "No RSS feeds match your filter."
    : 'No RSS feeds configured. Click "Add Feed" to add one.';
  const rulesEmpty = hasSearch
    ? "No download rules match your filter."
    : 'No download rules. Click "Add Rule" to create one.';
  const seriesEmpty = hasSearch
    ? "No tracked series match your filter."
    : 'No tracked series. Click "Add Series" to track a show.';
  const notificationsEmpty = hasSearch
    ? "No notifications match your filter."
    : 'No notifications configured. Click "Add Notification" to add a Webhook, Pushover, or Pushbullet target.';

  const itemSize = (item: RssItem) =>
    item.size_bytes > 0 ? formatBytes(item.size_bytes) : "-";

  const itemStatus = (item: RssItem) =>
    item.downloaded ? (
      <span className="flex items-center gap-1 text-success text-xs">
        <BsCheckCircleFill className="w-3 h-3" /> Done
      </span>
    ) : (
      <span className="text-xs text-secondary">Pending</span>
    );

  const itemActions = (item: RssItem) => (
    <div className="inline-flex items-center gap-1">
      {!item.downloaded && item.url && (
        <button
          onClick={() => handleDownload(item)}
          disabled={downloadingId === item.id}
          className={btnSmCls}
          title="Download"
          aria-label={`Download ${item.title}`}
        >
          {downloadingId === item.id ? (
            <Spinner />
          ) : (
            <BsDownload className="w-3.5 h-3.5" />
          )}
        </button>
      )}
      <button
        type="button"
        onClick={() => {
          setEditingSeries(null);
          setSeriesPrefill(deriveSeriesPrefillFromItem(item));
          setSeriesModalOpen(true);
        }}
        className={btnSmCls}
        title="Add to Series"
        aria-label={`Add ${item.title} to Series`}
      >
        <BsPlus className="w-3.5 h-3.5" />
      </button>
    </div>
  );

  const enabledBadge = (enabled: boolean) => (
    <span className={enabledBadgeCls(enabled)}>
      {enabled ? "Active" : "Disabled"}
    </span>
  );

  const feedActions = (feed: RssFeedConfig) => (
    <>
      <button
        onClick={() => {
          setEditingFeed(feed);
          setFeedModalOpen(true);
        }}
        className={btnSmCls}
        title="Edit"
        aria-label={`Edit feed ${feed.name}`}
      >
        <BsPencil className="w-3.5 h-3.5" />
      </button>
      <button
        onClick={() => handleDeleteFeed(feed.name)}
        className={`${btnSmCls} hover:text-error`}
        title="Delete"
        aria-label={`Delete feed ${feed.name}`}
      >
        <BsTrash className="w-3.5 h-3.5" />
      </button>
    </>
  );

  const ruleActions = (rule: RssRule) => (
    <>
      <button
        onClick={() => {
          setEditingRule(rule);
          setRuleModalOpen(true);
        }}
        className={btnSmCls}
        title="Edit"
        aria-label={`Edit rule ${rule.name}`}
      >
        <BsPencil className="w-3.5 h-3.5" />
      </button>
      <button
        onClick={() => handleDeleteRule(rule.id)}
        className={`${btnSmCls} hover:text-error`}
        title="Delete"
        aria-label={`Delete rule ${rule.name}`}
      >
        <BsTrash className="w-3.5 h-3.5" />
      </button>
    </>
  );

  const seriesActions = (entry: RssSeries) => (
    <>
      <button
        onClick={() => {
          setEditingSeries(entry);
          setSeriesModalOpen(true);
        }}
        className={btnSmCls}
        title="Edit"
        aria-label={`Edit series ${entry.name}`}
      >
        <BsPencil className="w-3.5 h-3.5" />
      </button>
      <button
        onClick={() => handleDeleteSeries(entry.id)}
        className={`${btnSmCls} hover:text-error`}
        title="Delete"
        aria-label={`Delete series ${entry.name}`}
      >
        <BsTrash className="w-3.5 h-3.5" />
      </button>
    </>
  );

  const notificationActions = (target: RssNotificationTarget) => (
    <>
      <button
        onClick={() => handleTestNotification(target.id)}
        disabled={testingNotificationId === target.id}
        className={btnSmCls}
        title="Send test notification"
        aria-label={`Test notification ${target.name}`}
      >
        {testingNotificationId === target.id ? (
          <Spinner />
        ) : (
          <BsBell className="w-3.5 h-3.5" />
        )}
      </button>
      <button
        onClick={() => {
          setEditingNotification(target);
          setNotificationModalOpen(true);
        }}
        className={btnSmCls}
        title="Edit"
        aria-label={`Edit notification ${target.name}`}
      >
        <BsPencil className="w-3.5 h-3.5" />
      </button>
      <button
        onClick={() => handleDeleteNotification(target.id)}
        className={`${btnSmCls} hover:text-error`}
        title="Delete"
        aria-label={`Delete notification ${target.name}`}
      >
        <BsTrash className="w-3.5 h-3.5" />
      </button>
    </>
  );

  // Only before the first load: a refresh must not close an open dialog.
  if (loading && !loadedOnce && items.length === 0) {
    return (
      <div className="flex justify-center items-center h-full">
        <Spinner />
      </div>
    );
  }

  return (
    <div className="h-full flex flex-col">
      {/* Header */}
      <div className="flex flex-wrap items-center justify-between gap-2 px-3 py-2 border-b border-divider">
        <div className="flex items-center gap-1 overflow-x-auto">
          <button onClick={() => setTab("items")} className={tabCls("items")}>
            Items
          </button>
          <button onClick={() => setTab("feeds")} className={tabCls("feeds")}>
            Feeds ({feeds.length})
          </button>
          <button onClick={() => setTab("rules")} className={tabCls("rules")}>
            Rules ({rules.length})
          </button>
          <button onClick={() => setTab("series")} className={tabCls("series")}>
            Series ({series.length})
          </button>
          <button
            onClick={() => setTab("notifications")}
            className={tabCls("notifications")}
          >
            Notifications ({notifications.length})
          </button>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <div className="relative w-44 max-w-full min-w-0 shrink">
            <GoSearch className="absolute left-2 top-1/2 -translate-y-1/2 w-3.5 h-3.5 text-tertiary" />
            <input
              type="text"
              data-search-input
              aria-label="Filter RSS"
              aria-describedby={
                tab === "items" ? "rss-item-filter-hint" : undefined
              }
              title={
                tab === "items"
                  ? 'Spaces separate terms that must all match. "quotes" keep a phrase together, -term excludes, /pattern/ is a case-insensitive regex. For a literal leading - or /, type \\- or \\/ or use quotes.'
                  : undefined
              }
              value={localSearch}
              onChange={handleSearchChange}
              placeholder="Filter RSS…"
              className="pl-7 pr-7 py-1 w-full text-xs bg-surface border border-divider rounded focus-ring focus:border-primary placeholder:text-tertiary"
            />
            {localSearch && (
              <button
                type="button"
                onClick={clearSearch}
                aria-label="Clear search"
                className="absolute right-1 top-1/2 -translate-y-1/2 p-1 text-tertiary hover:text-secondary rounded cursor-pointer focus-ring"
              >
                <GoX className="w-3.5 h-3.5" />
              </button>
            )}
          </div>
          {tab === "items" && (
            <span
              id="rss-item-filter-hint"
              className="text-[11px] text-tertiary min-w-0"
            >
              all terms &quot;phrase&quot; -exclude /regex/ (any case), literal
              \- \/ or quotes
            </span>
          )}
          {tab === "items" && (
            // Always mounted so screen readers announce warnings as they appear.
            // Zero width plus the negative margin (the flex gap) keep a warning
            // from widening the toolbar and moving the input sideways while typing.
            <div
              role="status"
              className={
                itemSearchWarnings.length > 0
                  ? "order-last w-0 min-w-full -mr-2 text-xs text-warning wrap-anywhere"
                  : "sr-only"
              }
            >
              {itemSearchWarnings.map((warning) => (
                <p key={warning}>{warning}</p>
              ))}
            </div>
          )}
          {tab === "items" && (
            <select
              className={selectSmCls}
              aria-label="Filter by feed"
              value={selectedFeedFilter ?? ""}
              onChange={(e) => setSelectedFeedFilter(e.target.value || null)}
            >
              <option value="">All feeds</option>
              {enabledFeedNames.map((f) => (
                <option key={f} value={f}>
                  {f}
                </option>
              ))}
            </select>
          )}
          {tab === "feeds" && (
            <button
              onClick={() => {
                setEditingFeed(null);
                setFeedModalOpen(true);
              }}
              className="flex items-center gap-1 px-2 py-1 text-xs text-white bg-primary-bg rounded hover:bg-primary-bg-hover cursor-pointer focus-ring"
            >
              <BsPlus className="w-4 h-4" /> Add Feed
            </button>
          )}
          {tab === "rules" && (
            <button
              onClick={() => {
                setEditingRule(null);
                setRuleModalOpen(true);
              }}
              className="flex items-center gap-1 px-2 py-1 text-xs text-white bg-primary-bg rounded hover:bg-primary-bg-hover cursor-pointer focus-ring"
            >
              <BsPlus className="w-4 h-4" /> Add Rule
            </button>
          )}
          {tab === "series" && (
            <>
              <button
                onClick={() => {
                  setEditingSeries(null);
                  setSeriesModalOpen(true);
                }}
                className="flex items-center gap-1 px-2 py-1 text-xs text-white bg-primary-bg rounded hover:bg-primary-bg-hover cursor-pointer focus-ring"
              >
                <BsPlus className="w-4 h-4" /> Add Series
              </button>
              <button
                type="button"
                onClick={() => setImportSeriesModalOpen(true)}
                className="flex items-center gap-1 px-2 py-1 text-xs bg-surface text-secondary border border-divider rounded hover:bg-surface-raised hover:text-text cursor-pointer focus-ring"
              >
                <BsUpload className="w-3.5 h-3.5" /> Import
              </button>
            </>
          )}
          {tab === "notifications" && (
            <button
              onClick={() => {
                setEditingNotification(null);
                setNotificationModalOpen(true);
              }}
              className="flex items-center gap-1 px-2 py-1 text-xs text-white bg-primary-bg rounded hover:bg-primary-bg-hover cursor-pointer focus-ring"
            >
              <BsPlus className="w-4 h-4" /> Add Notification
            </button>
          )}
        </div>
      </div>

      {/* Content */}
      <div className="flex-1 min-h-0 overflow-auto">
        {tab === "items" && (
          <>
            <div className="sm:hidden flex items-center justify-end px-3 py-2 border-b border-divider">
              <select
                className={selectSmCls}
                aria-label="Sort items by"
                value={`${itemsSortColumn}:${itemsSortDirection}`}
                onChange={(e) => {
                  const [col, dir] = e.target.value.split(":") as [
                    RssItemSortColumn,
                    SortToggleDirection,
                  ];
                  setItemsSort(col, dir);
                }}
              >
                {RSS_ITEM_SORT_COLUMNS.flatMap((col) => [
                  <option key={`${col}:desc`} value={`${col}:desc`}>
                    {RSS_ITEM_SORT_LABELS[col]} ↓
                  </option>,
                  <option key={`${col}:asc`} value={`${col}:asc`}>
                    {RSS_ITEM_SORT_LABELS[col]} ↑
                  </option>,
                ])}
              </select>
            </div>
            <table className="w-full hidden sm:table">
              <thead className="sticky top-0 bg-surface-raised z-10">
                <tr className="border-b border-divider">
                  {itemSortHeader("title")}
                  {itemSortHeader("feed", "hidden lg:table-cell")}
                  {itemSortHeader("published", "hidden lg:table-cell")}
                  {itemSortHeader("size", "hidden md:table-cell")}
                  {itemSortHeader("status")}
                  <th className={thCls} style={{ width: 40 }}></th>
                </tr>
              </thead>
              <tbody>
                {sortedItems.map((item) => (
                  <tr
                    key={item.id}
                    className="border-b border-divider hover:bg-surface/50"
                  >
                    <td
                      className={`${tdCls} max-w-xs truncate`}
                      title={item.title}
                    >
                      {item.title}
                    </td>
                    <td
                      className={`${tdCls} hidden lg:table-cell text-secondary`}
                    >
                      {item.feed_name}
                    </td>
                    <td
                      className={`${tdCls} hidden lg:table-cell text-secondary`}
                    >
                      {formatDate(item.published_at)}
                    </td>
                    <td
                      className={`${tdCls} hidden md:table-cell text-secondary`}
                    >
                      {itemSize(item)}
                    </td>
                    <td className={tdCls}>{itemStatus(item)}</td>
                    <td className={tdCls}>{itemActions(item)}</td>
                  </tr>
                ))}
                {sortedItems.length === 0 && (
                  <tr>
                    <td colSpan={6} className={emptyCls}>
                      {itemsEmpty}
                    </td>
                  </tr>
                )}
              </tbody>
            </table>
            <StackedList label="RSS items" empty={itemsEmpty}>
              {sortedItems.map((item) => (
                <StackedRow
                  key={item.id}
                  title={item.title}
                  meta={[
                    item.feed_name,
                    formatDate(item.published_at),
                    itemSize(item),
                  ]}
                  status={itemStatus(item)}
                  actions={itemActions(item)}
                />
              ))}
            </StackedList>
          </>
        )}

        {tab === "feeds" && (
          <>
            <table className="w-full hidden sm:table">
              <thead className="sticky top-0 bg-surface-raised z-10">
                <tr className="border-b border-divider">
                  <th className={thCls}>Name</th>
                  <th className={`${thCls} hidden lg:table-cell`}>URL</th>
                  <th className={`${thCls} hidden md:table-cell`}>Interval</th>
                  <th className={`${thCls} hidden md:table-cell`}>Category</th>
                  <th className={thCls}>Status</th>
                  <th className={thCls} style={{ width: 80 }}></th>
                </tr>
              </thead>
              <tbody>
                {filteredFeeds.map((feed) => (
                  <tr
                    key={feed.name}
                    className="border-b border-divider hover:bg-surface/50"
                  >
                    <td className={`${tdCls} font-medium`}>{feed.name}</td>
                    <td
                      className={`${tdCls} hidden lg:table-cell text-secondary max-w-xs truncate`}
                      title={feed.url}
                    >
                      {feed.url}
                    </td>
                    <td
                      className={`${tdCls} hidden md:table-cell text-secondary`}
                    >
                      {formatDuration(feed.poll_interval_secs)}
                    </td>
                    <td
                      className={`${tdCls} hidden md:table-cell text-secondary`}
                    >
                      {feed.category || "-"}
                    </td>
                    <td className={tdCls}>{enabledBadge(feed.enabled)}</td>
                    <td className={`${tdCls} flex gap-1`}>
                      {feedActions(feed)}
                    </td>
                  </tr>
                ))}
                {filteredFeeds.length === 0 && (
                  <tr>
                    <td colSpan={6} className={emptyCls}>
                      {feedsEmpty}
                    </td>
                  </tr>
                )}
              </tbody>
            </table>
            <StackedList label="RSS feeds" empty={feedsEmpty}>
              {filteredFeeds.map((feed) => (
                <StackedRow
                  key={feed.name}
                  title={feed.name}
                  meta={[
                    feed.url,
                    formatDuration(feed.poll_interval_secs),
                    feed.category,
                  ]}
                  status={enabledBadge(feed.enabled)}
                  actions={feedActions(feed)}
                />
              ))}
            </StackedList>
          </>
        )}

        {tab === "rules" && (
          <>
            <table className="w-full hidden sm:table">
              <thead className="sticky top-0 bg-surface-raised z-10">
                <tr className="border-b border-divider">
                  <th className={thCls}>Name</th>
                  <th className={`${thCls} hidden lg:table-cell`}>Pattern</th>
                  <th className={`${thCls} hidden md:table-cell`}>Feeds</th>
                  <th className={`${thCls} hidden md:table-cell`}>Category</th>
                  <th className={thCls}>Status</th>
                  <th className={thCls} style={{ width: 80 }}></th>
                </tr>
              </thead>
              <tbody>
                {filteredRules.map((rule) => (
                  <tr
                    key={rule.id}
                    className="border-b border-divider hover:bg-surface/50"
                  >
                    <td className={`${tdCls} font-medium`}>{rule.name}</td>
                    <td
                      className={`${tdCls} hidden lg:table-cell text-secondary font-mono text-xs max-w-xs truncate`}
                      title={rule.match_regex}
                    >
                      {rule.match_regex}
                    </td>
                    <td
                      className={`${tdCls} hidden md:table-cell text-secondary`}
                    >
                      {rule.feed_names.join(", ")}
                    </td>
                    <td
                      className={`${tdCls} hidden md:table-cell text-secondary`}
                    >
                      {rule.category || "-"}
                    </td>
                    <td className={tdCls}>{enabledBadge(rule.enabled)}</td>
                    <td className={`${tdCls} flex gap-1`}>
                      {ruleActions(rule)}
                    </td>
                  </tr>
                ))}
                {filteredRules.length === 0 && (
                  <tr>
                    <td colSpan={6} className={emptyCls}>
                      {rulesEmpty}
                    </td>
                  </tr>
                )}
              </tbody>
            </table>
            <StackedList label="RSS rules" empty={rulesEmpty}>
              {filteredRules.map((rule) => (
                <StackedRow
                  key={rule.id}
                  title={rule.name}
                  meta={[
                    rule.match_regex,
                    rule.feed_names.join(", "),
                    rule.category,
                  ]}
                  status={enabledBadge(rule.enabled)}
                  actions={ruleActions(rule)}
                />
              ))}
            </StackedList>
          </>
        )}

        {tab === "series" && (
          <>
            <table className="w-full hidden sm:table">
              <thead className="sticky top-0 bg-surface-raised z-10">
                <tr className="border-b border-divider">
                  <th className={thCls}>Show</th>
                  <th className={thCls}>Quality</th>
                  <th className={thCls}>Group</th>
                  <th className={`${thCls} hidden lg:table-cell`}>Feeds</th>
                  <th className={`${thCls} hidden md:table-cell`}>Latest</th>
                  <th className={thCls}>Status</th>
                  <th className={thCls} style={{ width: 80 }}></th>
                </tr>
              </thead>
              <tbody>
                {filteredSeries.map((entry) => (
                  <tr
                    key={entry.id}
                    className="border-b border-divider hover:bg-surface/50"
                  >
                    <td className={`${tdCls} font-medium`}>
                      <button
                        type="button"
                        onClick={() => setViewingSeries(entry)}
                        className="text-left hover:text-primary hover:underline cursor-pointer focus-ring rounded"
                      >
                        {entry.name}
                      </button>
                      {entry.destination_path && (
                        <div
                          className="text-xs font-normal font-mono text-tertiary truncate max-w-xs"
                          title={entry.destination_path}
                        >
                          {entry.destination_path}
                        </div>
                      )}
                    </td>
                    <td className={`${tdCls} text-secondary`}>
                      {seriesQualityLabel(entry)}
                    </td>
                    <td className={`${tdCls} text-secondary`}>
                      {seriesGroupLabel(entry)}
                    </td>
                    <td
                      className={`${tdCls} hidden lg:table-cell text-secondary`}
                    >
                      {seriesFeedsLabel(entry)}
                    </td>
                    <td
                      className={`${tdCls} hidden md:table-cell text-secondary font-mono text-xs`}
                    >
                      {seriesLatestLabel(entry)}
                    </td>
                    <td className={tdCls}>{enabledBadge(entry.enabled)}</td>
                    <td className={`${tdCls} flex gap-1`}>
                      {seriesActions(entry)}
                    </td>
                  </tr>
                ))}
                {filteredSeries.length === 0 && (
                  <tr>
                    <td colSpan={7} className={emptyCls}>
                      {seriesEmpty}
                    </td>
                  </tr>
                )}
              </tbody>
            </table>
            <StackedList label="RSS series" empty={seriesEmpty}>
              {filteredSeries.map((entry) => (
                <StackedRow
                  key={entry.id}
                  title={entry.name}
                  onTitleClick={() => setViewingSeries(entry)}
                  meta={[
                    seriesQualityLabel(entry),
                    seriesGroupLabel(entry),
                    seriesLatestLabel(entry),
                    seriesFeedsLabel(entry),
                    entry.destination_path,
                  ]}
                  status={enabledBadge(entry.enabled)}
                  actions={seriesActions(entry)}
                />
              ))}
            </StackedList>
          </>
        )}

        {tab === "notifications" && (
          <>
            <table className="w-full hidden sm:table">
              <thead className="sticky top-0 bg-surface-raised z-10">
                <tr className="border-b border-divider">
                  <th className={thCls}>Name</th>
                  <th className={thCls}>Provider</th>
                  <th className={`${thCls} hidden md:table-cell`}>Target</th>
                  <th className={thCls}>Status</th>
                  <th className={thCls} style={{ width: 110 }}></th>
                </tr>
              </thead>
              <tbody>
                {filteredNotifications.map((target) => (
                  <tr
                    key={target.id}
                    className="border-b border-divider hover:bg-surface/50"
                  >
                    <td className={`${tdCls} font-medium`}>{target.name}</td>
                    <td className={`${tdCls} text-secondary`}>
                      {NOTIFICATION_KIND_LABELS[target.kind]}
                    </td>
                    <td
                      className={`${tdCls} hidden md:table-cell text-secondary max-w-xs truncate`}
                      title={notificationSummary(target)}
                    >
                      {notificationSummary(target)}
                    </td>
                    <td className={tdCls}>{enabledBadge(target.enabled)}</td>
                    <td className={`${tdCls} flex gap-1`}>
                      {notificationActions(target)}
                    </td>
                  </tr>
                ))}
                {filteredNotifications.length === 0 && (
                  <tr>
                    <td colSpan={5} className={emptyCls}>
                      {notificationsEmpty}
                    </td>
                  </tr>
                )}
              </tbody>
            </table>
            <StackedList label="RSS notifications" empty={notificationsEmpty}>
              {filteredNotifications.map((target) => (
                <StackedRow
                  key={target.id}
                  title={target.name}
                  meta={[
                    NOTIFICATION_KIND_LABELS[target.kind],
                    notificationSummary(target),
                  ]}
                  status={enabledBadge(target.enabled)}
                  actions={notificationActions(target)}
                />
              ))}
            </StackedList>
          </>
        )}
      </div>

      {/* Modals */}
      <FeedModal
        isOpen={feedModalOpen}
        onClose={() => setFeedModalOpen(false)}
        feed={editingFeed}
        onSaved={loadAll}
      />
      <RuleModal
        isOpen={ruleModalOpen}
        onClose={() => setRuleModalOpen(false)}
        rule={editingRule}
        feedNames={feedNames}
        onSaved={loadAll}
      />
      <SeriesModal
        isOpen={seriesModalOpen}
        onClose={() => {
          setSeriesModalOpen(false);
          setSeriesPrefill(null);
        }}
        series={editingSeries}
        prefill={seriesPrefill}
        feedNames={feedNames}
        existingSeries={series}
        onSaved={loadAll}
      />
      <ImportSeriesModal
        isOpen={importSeriesModalOpen}
        onClose={() => setImportSeriesModalOpen(false)}
        feedNames={feedNames}
        existingSeries={series}
        onSaved={loadAll}
      />
      <SeriesMatchesModal
        series={viewingSeries}
        onClose={() => setViewingSeries(null)}
        onEdit={(entry) => {
          setEditingSeries(entry);
          setSeriesModalOpen(true);
        }}
        onUpdated={loadAll}
      />
      <NotificationModal
        isOpen={notificationModalOpen}
        onClose={() => setNotificationModalOpen(false)}
        target={editingNotification}
        onSaved={loadAll}
      />
    </div>
  );
};
