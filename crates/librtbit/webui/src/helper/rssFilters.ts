import type {
  RssFeedConfig,
  RssItem,
  RssNotificationTarget,
  RssRule,
  RssSeries,
} from "../api-types";

export function normalizeRssSearchQuery(query: string): string {
  return query.trim().toLowerCase();
}

const MAX_REGEX_LENGTH = 128;
const MAX_CACHED_QUERIES = 50;
const MAX_WARNING_TERM_LENGTH = 40;

// Limits for isUnsafeRegexPattern.
const HIGH_REPEAT = 20;
const MAX_HIGH_REPEATS = 5;
const MAX_WILDCARD_REPEATS = 3;
const MAX_OPTIONAL_PARTS = 10;

interface FilterTerm {
  exclude: boolean;
  regex: RegExp | null;
  text: string;
}

interface ParsedQuery {
  terms: FilterTerm[];
  warnings: string[];
}

interface QueryToken {
  exclude: boolean;
  /** The text to search for, without quotes, escapes or the exclusion hyphen. */
  text: string;
  /** Set only for an unquoted, unescaped /pattern/flags token. */
  regex: { pattern: string; flags: string } | null;
}

const parsedQueryCache = new Map<string, ParsedQuery>();

const GROUP_OPEN = /^\((?:\?(?:[:=!]|<[=!]|<[^>]*>|[a-z-]*:))?/;
const REGEX_ATOM = /^(?:\\[pP]\{[^}]*\}|\\.|\[(?:\\.|[^\]\\])*\]|.)/s;
const QUANTIFIER = /^(?:([+*?])|\{(\d+)(,(\d*))?\})\??/;
const WILDCARD_ATOMS = new Set([
  ".",
  "[^]",
  "[\\s\\S]",
  "[\\S\\s]",
  "[\\d\\D]",
  "[\\D\\d]",
  "[\\w\\W]",
  "[\\W\\w]",
]);

function quantifierRange(match: RegExpExecArray): [number, number] {
  const [, symbol, min, comma, max] = match;
  if (symbol === "?") return [0, 1];
  if (symbol) return [symbol === "+" ? 1 : 0, Infinity];
  if (!comma) return [Number(min), Number(min)];
  return [Number(min), max ? Number(max) : Infinity];
}

/**
 * Best-effort static check for patterns that could backtrack long enough to
 * freeze the tab. Expects a pattern that already compiles. It rejects:
 * - a repeated group containing a quantifier or alternation: (a?)+, (a|a)*
 * - neighbouring repeats of the same atom or of wildcards: .*.*, \w+\w+
 * - too many high repeats, wildcard repeats or optional parts overall
 *
 * It only guards the user's own browser. It can't prove a pattern is fast, and
 * it rejects some harmless ones.
 */
function isUnsafeRegexPattern(pattern: string): boolean {
  const groups: {
    start: number;
    unsafe: boolean;
    previousRepeat: string | null;
  }[] = [];
  // The atom repeated immediately before the current position, if any.
  let previousRepeat: string | null = null;
  let highRepeats = 0;
  let wildcardRepeats = 0;
  let optionalParts = 0;
  const markEnclosingGroup = () => {
    if (groups.length > 0) groups[groups.length - 1].unsafe = true;
  };

  let i = 0;
  while (i < pattern.length) {
    const open = GROUP_OPEN.exec(pattern.slice(i));
    if (open) {
      groups.push({ start: i, unsafe: false, previousRepeat });
      i += open[0].length;
      continue;
    }
    if (pattern[i] === "|") {
      markEnclosingGroup();
      previousRepeat = null;
      i++;
      continue;
    }

    const group = pattern[i] === ")" ? groups.pop() : undefined;
    const atom = group
      ? pattern.slice(group.start, i + 1)
      : (REGEX_ATOM.exec(pattern.slice(i))?.[0] ?? pattern[i]);
    i = group ? i + 1 : i + atom.length;

    const quantifier = QUANTIFIER.exec(pattern.slice(i));
    if (group?.unsafe) markEnclosingGroup();
    if (!quantifier) {
      // A group boundary doesn't separate repeats: (.*)(.*) acts like .*.*
      if (!group) previousRepeat = null;
      continue;
    }
    i += quantifier[0].length;
    markEnclosingGroup();

    const [min, max] = quantifierRange(quantifier);
    if (group?.unsafe && max > 1) return true;
    if (min === max) {
      previousRepeat = null;
      continue;
    }

    const isWildcard = WILDCARD_ATOMS.has(atom);
    if (max > 1) {
      const before: string | null = group ? group.previousRepeat : previousRepeat;
      if (
        before !== null &&
        (before === atom || (isWildcard && WILDCARD_ATOMS.has(before)))
      ) {
        return true;
      }
      previousRepeat = atom;
    } else if (!group) {
      previousRepeat = null;
    }

    if (max > HIGH_REPEAT) {
      highRepeats++;
      if (isWildcard) wildcardRepeats++;
    } else {
      optionalParts++;
    }
    if (
      highRepeats > MAX_HIGH_REPEATS ||
      wildcardRepeats > MAX_WILDCARD_REPEATS ||
      optionalParts > MAX_OPTIONAL_PARTS
    ) {
      return true;
    }
  }
  return false;
}

/** Index of the `/` that ends a regex whose body begins at `start`, or -1. */
function findRegexEnd(
  query: string,
  start: number,
  allowSlashInClass: boolean,
): number {
  let inCharClass = false;
  for (let i = start; i < query.length; i++) {
    const ch = query[i];
    if (ch === "\\") i++;
    else if (allowSlashInClass && ch === "[") inCharClass = true;
    else if (ch === "]") inCharClass = false;
    else if (ch === "/" && !inCharClass) return i;
  }
  return -1;
}

/** Index of the quote that closes the one at `start`, or -1 if it is literal. */
function findClosingQuote(query: string, start: number): number {
  const quote = query[start];
  let end = query.indexOf(quote, start + 1);
  if (quote === "'") {
    // An apostrophe inside a word ("don't") doesn't close a phrase.
    while (end !== -1 && end + 1 < query.length && !/\s/.test(query[end + 1])) {
      end = query.indexOf(quote, end + 1);
    }
  }
  return end;
}

function tokenizeQuery(raw: string): QueryToken[] {
  const tokens: QueryToken[] = [];
  const query = raw.trim();
  const isTokenEnd = (index: number) =>
    index >= query.length || /\s/.test(query[index]);
  let i = 0;
  while (i < query.length) {
    if (isTokenEnd(i)) {
      i++;
      continue;
    }

    let exclude = false;
    if (query[i] === "-") {
      i++;
      if (isTokenEnd(i)) continue; // A lone hyphen is ignored.
      exclude = true;
    }

    if (query[i] === "/") {
      const start = i;
      let end = findRegexEnd(query, start + 1, true);
      // An unclosed "[" must not swallow the rest of the query.
      if (end === -1) end = findRegexEnd(query, start + 1, false);
      if (end === -1) {
        // Still being typed: search for everything after the slash as is.
        tokens.push({ exclude, text: query.slice(start), regex: null });
        break;
      }
      i = end + 1;
      while (!isTokenEnd(i)) i++;
      const text = query.slice(start, i);
      // Greedy, so an unescaped slash in the pattern (/a/b/) is allowed too.
      const match = /^\/(.+)\/([a-z]*)$/i.exec(text);
      const regex = match ? { pattern: match[1], flags: match[2] } : null;
      tokens.push({ exclude, text, regex });
      continue;
    }

    let text = "";
    if (query[i] === '"' || query[i] === "'") {
      const end = findClosingQuote(query, i);
      if (end !== -1) {
        text = query.slice(i + 1, end);
        i = end + 1;
      }
    }
    while (!isTokenEnd(i)) {
      // A backslash makes the next special character literal: \-foo, \/foo\/
      if (query[i] === "\\" && /^[-/"'\\]$/.test(query[i + 1] ?? "")) i++;
      text += query[i];
      i++;
    }
    if (text) tokens.push({ exclude, text, regex: null });
  }
  return tokens;
}

function compileFilterRegex(
  pattern: string,
  rawFlags: string,
): { regex: RegExp } | { rejected: string } {
  if (pattern.length > MAX_REGEX_LENGTH) {
    return { rejected: `is longer than ${MAX_REGEX_LENGTH} characters` };
  }
  // Default to case-insensitive and strip sticky/global flags so .test() is stateless.
  const strippedFlags = rawFlags.replace(/[gy]/g, "");
  const flags = strippedFlags.includes("i")
    ? strippedFlags
    : `${strippedFlags}i`;
  let regex: RegExp;
  try {
    regex = new RegExp(pattern, flags);
  } catch {
    return { rejected: "is not a valid regex" };
  }
  if (isUnsafeRegexPattern(pattern)) {
    return { rejected: "could be too slow to run" };
  }
  return { regex };
}

function fallbackWarning(token: QueryToken, reason: string): string {
  const source = `${token.exclude ? "-" : ""}${token.text}`;
  const shown =
    source.length > MAX_WARNING_TERM_LENGTH
      ? `${source.slice(0, MAX_WARNING_TERM_LENGTH)}…`
      : source;
  const effect = token.exclude
    ? "Only items containing that literal text are excluded."
    : "Searching for it as literal text instead.";
  return `${shown} ${reason}. ${effect}`;
}

function parseQuery(query: string): ParsedQuery {
  const cached = parsedQueryCache.get(query);
  if (cached) return cached;

  const terms: FilterTerm[] = [];
  const warnings = new Set<string>();
  for (const token of tokenizeQuery(query)) {
    let regex: RegExp | null = null;
    if (token.regex) {
      const result = compileFilterRegex(token.regex.pattern, token.regex.flags);
      if ("regex" in result) regex = result.regex;
      else warnings.add(fallbackWarning(token, result.rejected));
    }
    terms.push({
      exclude: token.exclude,
      regex,
      text: token.text.toLowerCase(),
    });
  }

  if (parsedQueryCache.size >= MAX_CACHED_QUERIES) {
    const oldestKey = parsedQueryCache.keys().next().value;
    if (oldestKey !== undefined) {
      parsedQueryCache.delete(oldestKey);
    }
  }
  const parsed = { terms, warnings: [...warnings] };
  parsedQueryCache.set(query, parsed);
  return parsed;
}

/** Explains each /regex/ in the query that is searched as literal text instead. */
export function getRssItemSearchWarnings(query: string): string[] {
  return parseQuery(query).warnings;
}

function termMatchesAnyField(
  lowerFields: string[],
  rawFields: string[],
  term: FilterTerm,
): boolean {
  if (term.regex) {
    const regex = term.regex;
    return rawFields.some((field) => regex.test(field));
  }
  return lowerFields.some((field) => field.includes(term.text));
}

function matchesSubstring(
  fields: (string | null | undefined)[],
  normalizedQuery: string,
): boolean {
  if (!normalizedQuery) return true;
  return fields.some((field) =>
    (field ?? "").toLowerCase().includes(normalizedQuery),
  );
}

export function matchesRssItemSearch(
  item: Pick<RssItem, "title" | "feed_name">,
  query: string,
): boolean {
  const { terms } = parseQuery(query);
  if (terms.length === 0) return true;
  const rawFields = [item.title ?? "", item.feed_name ?? ""];
  const lowerFields = rawFields.map((field) => field.toLowerCase());
  return terms.every((term) => {
    const matched = termMatchesAnyField(lowerFields, rawFields, term);
    return term.exclude ? !matched : matched;
  });
}

export function matchesRssFeedSearch(
  feed: Pick<RssFeedConfig, "name" | "url" | "category">,
  query: string,
): boolean {
  return matchesSubstring(
    [feed.name, feed.url, feed.category],
    normalizeRssSearchQuery(query),
  );
}

export function matchesRssRuleSearch(
  rule: Pick<RssRule, "name" | "match_regex" | "feed_names" | "category">,
  query: string,
): boolean {
  return matchesSubstring(
    [rule.name, rule.match_regex, rule.category, ...rule.feed_names],
    normalizeRssSearchQuery(query),
  );
}

export function matchesRssSeriesSearch(
  series: Pick<
    RssSeries,
    "name" | "quality" | "release_group" | "feed_names" | "category" | "destination_path"
  >,
  query: string,
): boolean {
  return matchesSubstring(
    [
      series.name,
      series.quality,
      series.release_group,
      series.category,
      series.destination_path,
      ...series.feed_names,
    ],
    normalizeRssSearchQuery(query),
  );
}

export function matchesRssNotificationSearch(
  target: Pick<RssNotificationTarget, "name" | "kind">,
  summary: string,
  query: string,
): boolean {
  return matchesSubstring(
    [target.name, target.kind, summary],
    normalizeRssSearchQuery(query),
  );
}
