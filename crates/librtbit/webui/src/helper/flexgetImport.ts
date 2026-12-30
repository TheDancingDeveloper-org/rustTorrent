export interface FlexgetSeriesEntry {
  name: string;
  quality: string | null;
  release_group: string | null;
  category: string | null;
  destination_path: string | null;
  enabled: boolean;
}

export interface FlexgetParseResult {
  entries: FlexgetSeriesEntry[];
  warnings: string[];
}

interface ParsedLine {
  indent: number;
  text: string;
  isListItem: boolean;
  lineNo: number;
}

interface SeriesOptions {
  quality: string | null;
  release_group: string | null;
  category: string | null;
  destination_path: string | null;
  enabled: boolean;
}

const EMPTY_OPTIONS: SeriesOptions = {
  quality: null,
  release_group: null,
  category: null,
  destination_path: null,
  enabled: true,
};

/**
 * Strip YAML `#` comments outside of single- or double-quoted strings.
 */
function stripYamlComment(line: string): string {
  let inSingle = false;
  let inDouble = false;
  for (let i = 0; i < line.length; i++) {
    const ch = line[i];
    if (ch === "'" && !inDouble) {
      if (inSingle && line[i + 1] === "'") {
        i++;
        continue;
      }
      inSingle = !inSingle;
    } else if (ch === '"' && !inSingle) {
      if (inDouble && line[i - 1] === "\\") {
        continue;
      }
      inDouble = !inDouble;
    } else if (ch === "#" && !inSingle && !inDouble) {
      // YAML comments start a line or follow whitespace.
      if (i === 0 || /\s/.test(line[i - 1])) {
        return line.slice(0, i);
      }
    }
  }
  return line;
}

/**
 * Remove matching single/double quotes and unescape common sequences.
 */
function unquoteScalar(raw: string): string {
  const trimmed = raw.trim();
  if (trimmed.length >= 2) {
    if (trimmed.startsWith('"') && trimmed.endsWith('"')) {
      return trimmed
        .slice(1, -1)
        .replace(/\\"/g, '"')
        .replace(/\\\\/g, "\\");
    }
    if (trimmed.startsWith("'") && trimmed.endsWith("'")) {
      return trimmed.slice(1, -1).replace(/''/g, "'");
    }
  }
  return trimmed;
}

/**
 * Split a YAML mapping line into `[key, value]` at the first `:` outside quotes
 * followed by whitespace or end-of-line.
 */
function splitKeyValue(text: string): [string, string] | null {
  let inSingle = false;
  let inDouble = false;
  for (let i = 0; i < text.length; i++) {
    const ch = text[i];
    if (ch === "'" && !inDouble) {
      if (inSingle && text[i + 1] === "'") {
        i++;
        continue;
      }
      inSingle = !inSingle;
    } else if (ch === '"' && !inSingle) {
      if (inDouble && text[i - 1] === "\\") {
        continue;
      }
      inDouble = !inDouble;
    } else if (ch === ":" && !inSingle && !inDouble) {
      const next = text[i + 1];
      if (next === undefined || /\s/.test(next)) {
        const key = unquoteScalar(text.slice(0, i));
        const val = text.slice(i + 1).trim();
        return [key, val];
      }
    }
  }
  return null;
}

/**
 * Parse a simple YAML flow sequence like `[a, "b", c]`.
 */
function parseFlowList(raw: string): string[] | null {
  const trimmed = raw.trim();
  if (!trimmed.startsWith("[") || !trimmed.endsWith("]")) return null;
  const inner = trimmed.slice(1, -1).trim();
  if (!inner) return [];
  const items: string[] = [];
  let cur = "";
  let inSingle = false;
  let inDouble = false;
  for (let i = 0; i < inner.length; i++) {
    const ch = inner[i];
    if (ch === "'" && !inDouble) {
      if (inSingle && inner[i + 1] === "'") {
        cur += "''";
        i++;
        continue;
      }
      inSingle = !inSingle;
      cur += ch;
    } else if (ch === '"' && !inSingle) {
      if (inDouble && inner[i - 1] === "\\") {
        cur += ch;
        continue;
      }
      inDouble = !inDouble;
      cur += ch;
    } else if (ch === "," && !inSingle && !inDouble) {
      const val = unquoteScalar(cur);
      if (val) items.push(val);
      cur = "";
    } else {
      cur += ch;
    }
  }
  const last = unquoteScalar(cur);
  if (last) items.push(last);
  return items;
}

function preprocessLines(yaml: string): ParsedLine[] {
  const lines = yaml.replace(/\r\n?/g, "\n").split("\n");
  const result: ParsedLine[] = [];
  for (let i = 0; i < lines.length; i++) {
    const cleaned = stripYamlComment(lines[i]).replace(/\s+$/, "");
    if (!cleaned.trim()) continue;
    if (cleaned.trim() === "---" || cleaned.trim() === "...") continue;
    const indent = cleaned.length - cleaned.trimStart().length;
    const trimmed = cleaned.trimStart();
    if (trimmed === "-" || trimmed.startsWith("- ")) {
      result.push({
        indent,
        text: trimmed.slice(1).trim(),
        isListItem: true,
        lineNo: i + 1,
      });
    } else {
      result.push({
        indent,
        text: trimmed,
        isListItem: false,
        lineNo: i + 1,
      });
    }
  }
  return result;
}

function applyOption(
  opts: SeriesOptions,
  key: string,
  value: string,
  warnings: string[],
  lineNo: number,
  inSetBlock: boolean,
): void {
  const k = key.toLowerCase();
  if (!value) return;

  if (inSetBlock) {
    if (k === "path") {
      opts.destination_path = unquoteScalar(value) || null;
    } else if (k === "category") {
      opts.category = unquoteScalar(value) || null;
    }
    return;
  }

  if (k === "quality" || k === "target") {
    const q = unquoteScalar(value);
    if (q) opts.quality = q;
  } else if (k === "from_group" || k === "release_group") {
    const flow = parseFlowList(value);
    if (flow) {
      if (flow.length > 0) opts.release_group = flow[0];
      if (flow.length > 1) {
        warnings.push(
          `Line ${lineNo}: multiple release groups (${flow.join(", ")}); using "${flow[0]}".`,
        );
      }
    } else {
      const g = unquoteScalar(value);
      if (g) opts.release_group = g;
    }
  } else if (k === "path") {
    opts.destination_path = unquoteScalar(value) || null;
  } else if (k === "category") {
    opts.category = unquoteScalar(value) || null;
  } else if (k === "enabled") {
    const lowered = unquoteScalar(value).toLowerCase();
    if (lowered === "false" || lowered === "no" || lowered === "off") {
      opts.enabled = false;
    } else if (lowered === "true" || lowered === "yes" || lowered === "on") {
      opts.enabled = true;
    }
  }
}

function parseOptionsBlock(
  lines: ParsedLine[],
  startIdx: number,
  endIdx: number,
  base: SeriesOptions,
  warnings: string[],
): SeriesOptions {
  const opts: SeriesOptions = { ...base };
  let i = startIdx;
  while (i < endIdx) {
    const line = lines[i];
    if (line.isListItem) {
      i++;
      continue;
    }
    const kv = splitKeyValue(line.text);
    if (!kv) {
      i++;
      continue;
    }
    const [key, val] = kv;
    const keyLower = key.toLowerCase();

    if (keyLower === "set" && !val) {
      // Consume indented nested block under `set:`
      const setIndent = line.indent;
      i++;
      while (i < endIdx && lines[i].indent > setIndent) {
        if (!lines[i].isListItem) {
          const skv = splitKeyValue(lines[i].text);
          if (skv) {
            applyOption(opts, skv[0], skv[1], warnings, lines[i].lineNo, true);
          }
        }
        i++;
      }
      continue;
    }

    if ((keyLower === "from_group" || keyLower === "release_group") && !val) {
      const groupIndent = line.indent;
      const groups: string[] = [];
      i++;
      while (i < endIdx && lines[i].indent > groupIndent) {
        if (lines[i].isListItem && lines[i].text) {
          const g = unquoteScalar(lines[i].text);
          if (g) groups.push(g);
        }
        i++;
      }
      if (groups.length > 0) opts.release_group = groups[0];
      if (groups.length > 1) {
        warnings.push(
          `Line ${line.lineNo}: multiple release groups (${groups.join(", ")}); using "${groups[0]}".`,
        );
      }
      continue;
    }

    if (!val) {
      // Skip unrelated nested blocks (e.g. `timeframe:`, `parse_only:`, etc.)
      const blockIndent = line.indent;
      i++;
      while (i < endIdx && lines[i].indent > blockIndent) {
        i++;
      }
      continue;
    }

    applyOption(opts, key, val, warnings, line.lineNo, false);
    i++;
  }
  return opts;
}

function findBlockEnd(
  lines: ParsedLine[],
  startIdx: number,
  parentIndent: number,
): number {
  let i = startIdx;
  while (i < lines.length && lines[i].indent > parentIndent) {
    i++;
  }
  return i;
}

function mergeOptions(
  target: FlexgetSeriesEntry,
  incoming: FlexgetSeriesEntry,
): void {
  if (!target.quality && incoming.quality) target.quality = incoming.quality;
  if (!target.release_group && incoming.release_group) {
    target.release_group = incoming.release_group;
  }
  if (!target.category && incoming.category) {
    target.category = incoming.category;
  }
  if (!target.destination_path && incoming.destination_path) {
    target.destination_path = incoming.destination_path;
  }
}

function parseSeriesList(
  lines: ParsedLine[],
  startIdx: number,
  endIdx: number,
  groupDefaults: SeriesOptions,
  warnings: string[],
  out: FlexgetSeriesEntry[],
): void {
  let i = startIdx;
  while (i < endIdx) {
    const line = lines[i];
    if (!line.isListItem) {
      i++;
      continue;
    }
    const itemIndent = line.indent;
    const itemEnd = findBlockEnd(lines, i + 1, itemIndent);
    const text = line.text;

    if (!text) {
      i = itemEnd;
      continue;
    }

    // Check if this list item is a mapping (`- Show Name:` or `- Show Name: { ... }`)
    const kv = splitKeyValue(text);
    // Avoid treating show titles containing `: ` like `Star Trek: Strange New Worlds`
    // as a mapping when there are no nested option lines and the value isn't empty.
    const hasNestedLines = itemEnd > i + 1;
    const isMapping = kv !== null && (kv[1] === "" || hasNestedLines);

    if (isMapping && kv) {
      const showName = kv[0].trim();
      if (showName) {
        const opts = hasNestedLines
          ? parseOptionsBlock(lines, i + 1, itemEnd, groupDefaults, warnings)
          : { ...groupDefaults };
        out.push({
          name: showName,
          quality: opts.quality,
          release_group: opts.release_group,
          category: opts.category,
          destination_path: opts.destination_path,
          enabled: opts.enabled,
        });
      }
    } else {
      const showName = unquoteScalar(text);
      if (showName) {
        out.push({
          name: showName,
          quality: groupDefaults.quality,
          release_group: groupDefaults.release_group,
          category: groupDefaults.category,
          destination_path: groupDefaults.destination_path,
          enabled: groupDefaults.enabled,
        });
      }
    }

    i = itemEnd;
  }
}

function parseSeriesBlock(
  lines: ParsedLine[],
  startIdx: number,
  endIdx: number,
  warnings: string[],
  out: FlexgetSeriesEntry[],
): void {
  if (startIdx >= endIdx) return;

  // Case 1: Direct list of shows (`series:\n  - Show A\n  - Show B`)
  if (lines[startIdx].isListItem) {
    parseSeriesList(lines, startIdx, endIdx, EMPTY_OPTIONS, warnings, out);
    return;
  }

  // Case 2: Grouped series mapping (`series:\n  settings:\n    ...\n  720p:\n    - Show A`)
  const settingsByGroup = new Map<string, SeriesOptions>();
  const groups: Array<{ name: string; start: number; end: number }> = [];

  let i = startIdx;
  while (i < endIdx) {
    const line = lines[i];
    if (line.isListItem) {
      i++;
      continue;
    }
    const kv = splitKeyValue(line.text);
    if (!kv) {
      i++;
      continue;
    }
    const [key, val] = kv;
    const blockEnd = findBlockEnd(lines, i + 1, line.indent);

    if (key.toLowerCase() === "settings" && !val) {
      // Parse per-group defaults under `settings:`
      let j = i + 1;
      while (j < blockEnd) {
        const gLine = lines[j];
        if (!gLine.isListItem) {
          const gkv = splitKeyValue(gLine.text);
          if (gkv && !gkv[1]) {
            const gEnd = findBlockEnd(lines, j + 1, gLine.indent);
            settingsByGroup.set(
              gkv[0].toLowerCase(),
              parseOptionsBlock(lines, j + 1, gEnd, EMPTY_OPTIONS, warnings),
            );
            j = gEnd;
            continue;
          }
        }
        j++;
      }
    } else if (!val) {
      groups.push({ name: key.toLowerCase(), start: i + 1, end: blockEnd });
    } else {
      const flow = parseFlowList(val);
      if (flow) {
        const groupKey = key.toLowerCase();
        const defaults = settingsByGroup.get(groupKey) ?? EMPTY_OPTIONS;
        for (const showName of flow) {
          out.push({
            name: showName,
            quality: defaults.quality,
            release_group: defaults.release_group,
            category: defaults.category,
            destination_path: defaults.destination_path,
            enabled: defaults.enabled,
          });
        }
      }
    }

    i = blockEnd;
  }

  for (const group of groups) {
    const defaults = settingsByGroup.get(group.name) ?? EMPTY_OPTIONS;
    parseSeriesList(lines, group.start, group.end, defaults, warnings, out);
  }
}

/**
 * Extract tracked TV series entries from a FlexGet YAML configuration.
 *
 * Scans all `series:` blocks (top-level, under `templates:`, or under `tasks:`),
 * supporting simple show lists, per-show option mappings, grouped series with
 * `settings:` inheritance, and flow lists. Entries are deduplicated
 * case-insensitively by show name.
 */
export function parseFlexgetSeriesYaml(yaml: string): FlexgetParseResult {
  const warnings: string[] = [];
  if (!yaml.trim()) {
    return { entries: [], warnings };
  }

  const lines = preprocessLines(yaml);
  const rawEntries: FlexgetSeriesEntry[] = [];
  let foundSeriesBlock = false;

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    if (line.isListItem) continue;
    const kv = splitKeyValue(line.text);
    if (!kv) continue;
    const [key, val] = kv;
    if (key.toLowerCase() !== "series") continue;

    foundSeriesBlock = true;
    if (val) {
      const flow = parseFlowList(val);
      if (flow) {
        for (const showName of flow) {
          rawEntries.push({
            name: showName,
            ...EMPTY_OPTIONS,
          });
        }
      } else {
        warnings.push(
          `Line ${line.lineNo}: unsupported inline series value "${val}".`,
        );
      }
      continue;
    }

    const blockEnd = findBlockEnd(lines, i + 1, line.indent);
    parseSeriesBlock(lines, i + 1, blockEnd, warnings, rawEntries);
    i = blockEnd - 1;
  }

  if (!foundSeriesBlock) {
    warnings.push(
      "No `series:` section found. Paste a FlexGet YAML config containing a `series:` block.",
    );
    return { entries: [], warnings };
  }

  const deduped: FlexgetSeriesEntry[] = [];
  const byName = new Map<string, FlexgetSeriesEntry>();
  for (const entry of rawEntries) {
    const name = entry.name.trim();
    if (!name) continue;
    const key = name.toLowerCase();
    const existing = byName.get(key);
    if (existing) {
      mergeOptions(existing, entry);
    } else {
      const copy: FlexgetSeriesEntry = { ...entry, name };
      byName.set(key, copy);
      deduped.push(copy);
    }
  }

  return { entries: deduped, warnings };
}
