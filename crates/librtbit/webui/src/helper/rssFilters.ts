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

interface FilterTerm {
  exclude: boolean;
  regex: RegExp | null;
  text: string;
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
      if (ch === '"' || ch === "'") {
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
      // Default to case-insensitive and strip sticky/global flags so .test() is stateless.
      const flags = rawFlags.replace(/[gy]/g, "").includes("i")
        ? rawFlags.replace(/[gy]/g, "")
        : `${rawFlags.replace(/[gy]/g, "")}i`;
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

    const lower = body.toLowerCase();
    if (lower) {
      terms.push({ exclude, regex: null, text: lower });
    }
  }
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

function matchesAnyField(
  fields: (string | null | undefined)[],
  query: string,
): boolean {
  const terms = parseFilterTerms(query);
  if (terms.length === 0) return true;
  const rawFields = fields.map((field) => field ?? "");
  const lowerFields = rawFields.map((field) => field.toLowerCase());
  return terms.every((term) => {
    const matched = termMatchesAnyField(lowerFields, rawFields, term);
    return term.exclude ? !matched : matched;
  });
}

export function matchesRssItemSearch(
  item: Pick<RssItem, "title" | "feed_name">,
  query: string,
): boolean {
  return matchesAnyField([item.title, item.feed_name], query);
}

export function matchesRssFeedSearch(
  feed: Pick<RssFeedConfig, "name" | "url" | "category">,
  query: string,
): boolean {
  return matchesAnyField([feed.name, feed.url, feed.category], query);
}

export function matchesRssRuleSearch(
  rule: Pick<RssRule, "name" | "match_regex" | "feed_names" | "category">,
  query: string,
): boolean {
  return matchesAnyField(
    [rule.name, rule.match_regex, rule.category, ...rule.feed_names],
    query,
  );
}

export function matchesRssSeriesSearch(
  series: Pick<
    RssSeries,
    "name" | "quality" | "release_group" | "feed_names" | "category"
  >,
  query: string,
): boolean {
  return matchesAnyField(
    [
      series.name,
      series.quality,
      series.release_group,
      series.category,
      ...series.feed_names,
    ],
    query,
  );
}

export function matchesRssNotificationSearch(
  target: Pick<RssNotificationTarget, "name" | "kind">,
  summary: string,
  query: string,
): boolean {
  return matchesAnyField([target.name, target.kind, summary], query);
}
