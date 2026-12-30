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

interface FilterTerm {
  exclude: boolean;
  regex: RegExp | null;
  text: string;
}

const parsedQueryCache = new Map<string, FilterTerm[]>();

function hasNestedQuantifier(pattern: string): boolean {
  // Reject groups that contain a quantifier (+, *, {) or alternation (|) and are
  // themselves repeated by a quantifier (+, *, {), preventing catastrophic
  // backtracking from patterns like /(a+)+/, /(.*)+/, or /(a|a)+$/.
  const stack: boolean[] = [];
  let inCharClass = false;
  for (let i = 0; i < pattern.length; i++) {
    const ch = pattern[i];
    if (ch === "\\") {
      i++;
      continue;
    }
    if (inCharClass) {
      if (ch === "]") inCharClass = false;
      continue;
    }
    if (ch === "[") {
      inCharClass = true;
      continue;
    }
    if (ch === "(") {
      stack.push(false);
      continue;
    }
    if (ch === ")") {
      const hadUnsafeContent = stack.pop() ?? false;
      const next = pattern[i + 1];
      const isRepeated = next === "+" || next === "*" || next === "{";
      if (hadUnsafeContent && isRepeated) {
        return true;
      }
      if ((hadUnsafeContent || isRepeated) && stack.length > 0) {
        stack[stack.length - 1] = true;
      }
      continue;
    }
    if (
      (ch === "+" || ch === "*" || ch === "{" || ch === "|") &&
      stack.length > 0
    ) {
      stack[stack.length - 1] = true;
    }
  }
  return false;
}

function tokenizeQuery(raw: string): string[] {
  const tokens: string[] = [];
  let i = 0;
  const trimmed = raw.trim();
  while (i < trimmed.length) {
    while (i < trimmed.length && /\s/.test(trimmed[i])) i++;
    if (i >= trimmed.length) break;

    let token = "";
    let inRegex = false;
    let inQuote: string | null = null;
    while (i < trimmed.length) {
      const ch = trimmed[i];
      if (!inQuote && !inRegex && /\s/.test(ch)) break;
      if (!inQuote && ch === "/" && (token === "" || token === "-")) {
        inRegex = true;
        token += ch;
        i++;
        continue;
      }
      if (inRegex) {
        token += ch;
        if (ch === "\\" && i + 1 < trimmed.length) {
          i++;
          token += trimmed[i];
        } else if (ch === "/") {
          inRegex = false;
          // Consume trailing regex flags (e.g. /batch/i).
          while (i + 1 < trimmed.length && /[a-z]/i.test(trimmed[i + 1])) {
            i++;
            token += trimmed[i];
          }
        }
        i++;
        continue;
      }
      if (inQuote) {
        if (ch === inQuote) {
          inQuote = null;
        } else {
          token += ch;
        }
        i++;
        continue;
      }
      // Only treat quotes as delimiters at the start of a token (or after leading '-')
      // and only when a matching closing quote exists later in the query, so ordinary
      // apostrophes like "JoJo's" or "don't" remain literal text.
      if (
        (ch === '"' || ch === "'") &&
        (token === "" || token === "-") &&
        trimmed.indexOf(ch, i + 1) !== -1
      ) {
        inQuote = ch;
        i++;
        continue;
      }
      token += ch;
      i++;
    }
    if (token) tokens.push(token);
  }
  return tokens;
}

function parseFilterTerms(query: string): FilterTerm[] {
  const cached = parsedQueryCache.get(query);
  if (cached) return cached;

  const terms: FilterTerm[] = [];
  for (const rawToken of tokenizeQuery(query)) {
    let exclude = false;
    let body = rawToken;
    if (body.startsWith("-") && body.length > 1) {
      exclude = true;
      body = body.slice(1);
    } else if (body === "-") {
      continue;
    }

    const regexMatch = body.match(/^\/(.+)\/([dgimsuvy]*)$/);
    if (regexMatch) {
      const [, pattern, rawFlags] = regexMatch;
      if (pattern.length <= MAX_REGEX_LENGTH && !hasNestedQuantifier(pattern)) {
        // Default to case-insensitive and strip sticky/global flags so .test() is stateless.
        const strippedFlags = rawFlags.replace(/[gy]/g, "");
        const flags = strippedFlags.includes("i")
          ? strippedFlags
          : `${strippedFlags}i`;
        try {
          terms.push({
            exclude,
            regex: new RegExp(pattern, flags),
            text: body.toLowerCase(),
          });
          continue;
        } catch {
          // Invalid regex falls back to literal substring matching.
        }
      }
    }

    const lower = body.toLowerCase();
    if (lower) {
      terms.push({ exclude, regex: null, text: lower });
    }
  }

  if (parsedQueryCache.size >= MAX_CACHED_QUERIES) {
    const oldestKey = parsedQueryCache.keys().next().value;
    if (oldestKey !== undefined) {
      parsedQueryCache.delete(oldestKey);
    }
  }
  parsedQueryCache.set(query, terms);
  return terms;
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
  const terms = parseFilterTerms(query);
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
