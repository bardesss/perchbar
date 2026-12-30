// Reads CHANGELOG.md, in the fixed shape that changelog.test.ts checks. The
// notes of a new version have the same shape but come from the internet.

const KINDS = ["Added", "Changed", "Fixed", "Removed"] as const;
export type Kind = (typeof KINDS)[number];

export interface Part {
  style: "text" | "bold" | "code";
  text: string;
}

export interface Section {
  kind: Kind;
  items: Part[][];
}

export interface Release {
  version: string;
  date: string;
  sections: Section[];
}

export interface Shown extends Release {
  status: "available" | "installed" | null;
}

/**
 * The versions in `text`, in its own order, without Unreleased. Never throws:
 * `skipped` gets each line inside a version that is not understood.
 */
export function parseChangelog(text: string, skipped?: (line: string) => void): Release[] {
  const releases: Release[] = [];
  let release: Release | null = null;
  let section: Section | null = null;
  /** The lines of the item being read. */
  let item: string[] = [];

  const endItem = () => {
    if (item.length > 0) section?.items.push(parts(item.join(" ")));
    item = [];
  };

  for (const line of text.replace(/^\ufeff/, "").split(/\r?\n/)) {
    if (line.startsWith("## ")) {
      endItem();
      release = section = null;
      const m = /^## \[(\d+\.\d+\.\d+)\] - (\d{4}-\d{2}-\d{2})\s*$/.exec(line);
      if (m) releases.push((release = { version: m[1], date: m[2], sections: [] }));
      else if (line.trimEnd() !== "## [Unreleased]") skipped?.(line);
    } else if (!release) {
      // The introduction, or Unreleased.
    } else if (line.trim() === "" || /^\[[^\]]+\]: /.test(line)) {
      endItem();
    } else if (line.startsWith("### ")) {
      endItem();
      const kind = KINDS.find((k) => k === line.slice(4).trimEnd());
      section = kind ? { kind, items: [] } : null;
      if (section) release.sections.push(section);
      else skipped?.(line);
    } else if (section && line.startsWith("- ")) {
      endItem();
      item = [line.slice(2).trim()];
    } else if (item.length > 0 && /^ {2,}[^\s*+-]/.test(line)) {
      item.push(line.trim());
    } else {
      skipped?.(line);
    }
  }
  endItem();
  return releases;
}

/** Bold, code and links. Of a link only the text is kept. */
function parts(text: string): Part[] {
  const found: Part[] = [];
  const add = (style: Part["style"], text: string) => {
    const last = found.at(-1);
    if (style === "text" && last?.style === "text") last.text += text;
    else if (text) found.push({ style, text });
  };
  // Each part stops at its own opening sign, so that long text with many of
  // them is not read over and over.
  const signs = /\*\*([^*]+)\*\*|`([^`]+)`|\[([^[\]]+)\]\([^()\s]*\)/g;
  let end = 0;
  for (const m of text.matchAll(signs)) {
    add("text", text.slice(end, m.index));
    if (m[1]) add("bold", m[1]);
    else if (m[2]) add("code", m[2]);
    else add("text", m[3]);
    end = m.index + m[0].length;
  }
  add("text", text.slice(end));
  return found;
}

/** Negative when `a` is older. Only the numbers count. */
export function compareVersions(a: string, b: string): number {
  const numbers = (v: string) => v.split(/[-+]/)[0].split(".").map(Number);
  const [x, y] = [numbers(a), numbers(b)];
  return x[0] - y[0] || x[1] - y[1] || x[2] - y[2];
}

/** Whether `notes` say what changed in `version`. */
export function covers(notes: string | null, version: string): boolean {
  return parseChangelog(notes ?? "").some(
    (r) => compareVersions(r.version, version) === 0 && r.sections.some((s) => s.items.length > 0),
  );
}

/**
 * Newest first: from `notes` the versions after `installed` up to `found`,
 * then those in the app. `found` and `notes` are null without an update.
 */
export function releasesToShow(
  builtIn: string,
  installed: string,
  found: string | null,
  notes: string | null,
): Shown[] {
  const available = parseChangelog(notes ?? "")
    .filter(
      (r) =>
        found !== null &&
        compareVersions(r.version, installed) > 0 &&
        compareVersions(r.version, found) <= 0,
    )
    .map((r): Shown => ({ ...r, status: "available" }));
  const known = parseChangelog(builtIn).map(
    (r): Shown => ({
      ...r,
      status: compareVersions(r.version, installed) === 0 ? "installed" : null,
    }),
  );
  return [...available, ...known].sort((a, b) => compareVersions(b.version, a.version));
}
