import { describe, expect, test } from "vitest";
import changelog from "../../../CHANGELOG.md?raw";
import conf from "../../../app/tauri.conf.json";
import {
  compareVersions,
  covers,
  parseChangelog,
  releasesToShow,
  type Part,
  type Release,
} from "./changelog";

const text = (s: string): Part => ({ style: "text", text: s });

/** A changelog with one change in each version. */
const notes = (...versions: [string, string][]) =>
  versions.map(([v, change]) => `## [${v}] - 2026-01-02\n\n### Added\n\n- ${change}\n`).join("\n");

/** The parts of the only item. */
function item(markdown: string): Part[] {
  const [release] = parseChangelog(`## [1.0.0] - 2026-01-02\n### Added\n${markdown}`);
  expect(release.sections[0].items).toHaveLength(1);
  return release.sections[0].items[0];
}

const TWO = `# Changelog

An introduction, see [this](https://x.test).

## [0.2.0] - 2026-02-03

### Added

- One.
- Two.

### Fixed

- Three.

## [0.1.0] - 2026-01-02

### Added

- Four.

[0.2.0]: https://x.test/2
[0.1.0]: https://x.test/1
`;

const TWO_PARSED: Release[] = [
  {
    version: "0.2.0",
    date: "2026-02-03",
    sections: [
      { kind: "Added", items: [[text("One.")], [text("Two.")]] },
      { kind: "Fixed", items: [[text("Three.")]] },
    ],
  },
  {
    version: "0.1.0",
    date: "2026-01-02",
    sections: [{ kind: "Added", items: [[text("Four.")]] }],
  },
];

describe("parseChangelog", () => {
  test("reads versions, kinds and items", () => {
    const skipped: string[] = [];
    expect(parseChangelog(TWO, (line) => skipped.push(line))).toEqual(TWO_PARSED);
    expect(skipped).toEqual([]);
  });

  test("Windows line endings and a BOM give the same result", () => {
    expect(parseChangelog("\ufeff" + TWO.replaceAll("\n", "\r\n"))).toEqual(TWO_PARSED);
    expect(parseChangelog("\ufeff## [0.1.0] - 2026-01-02")).toHaveLength(1);
  });

  test("an item can run over several lines", () => {
    expect(item("- one\n  two")).toEqual([text("one two")]);
  });

  test("reads bold and code, and keeps only the text of a link", () => {
    expect(item("- **A** `b` ([#22](https://x.test)).")).toEqual([
      { style: "bold", text: "A" },
      text(" "),
      { style: "code", text: "b" },
      text(" (#22)."),
    ]);
  });

  test("HTML stays text", () => {
    expect(item("- <img src=x>")).toEqual([text("<img src=x>")]);
  });

  test("unknown text is skipped and reported", () => {
    const skipped: string[] = [];
    const releases = parseChangelog(
      "## [1.0.0] - 2026-01-02\nLoose.\n### Security\n- a\n### Fixed\n- b\n  - nested\n## Notes\n",
      (line) => skipped.push(line),
    );
    expect(releases[0].sections).toEqual([{ kind: "Fixed", items: [[text("b")]] }]);
    expect(skipped).toEqual(["Loose.", "### Security", "- a", "  - nested", "## Notes"]);
  });

  test("Unreleased is left out", () => {
    const skipped: string[] = [];
    const all = `## [Unreleased]\n### Added\n- Soon.\n${TWO}`;
    expect(parseChangelog(all, (line) => skipped.push(line))).toEqual(TWO_PARSED);
    expect(skipped).toEqual([]);
  });

  test.each(["", "## [", "{}", "## [x.y.z] - today\n- a"])("damaged text gives nothing: %j", (bad) => {
    expect(parseChangelog(bad)).toEqual([]);
  });

  // The notes of a new version are not signed: they must not hang the window.
  test.each(["[", "[a](", "**a", "`", "* "])("repeated %j does not take long", (piece) => {
    const start = performance.now();
    item("- " + piece.repeat(256 * 1024 / piece.length));
    expect(performance.now() - start).toBeLessThan(2000);
  });
});

test("compares versions as numbers", () => {
  expect(compareVersions("0.10.0", "0.9.0")).toBeGreaterThan(0);
  expect(compareVersions("0.9.9", "1.0.0")).toBeLessThan(0);
  expect(compareVersions("0.4.0", "0.4.0")).toBe(0);
  expect(compareVersions("0.5.0+build", "0.5.0")).toBe(0);
});

test("covers tells whether there is something to read about a version", () => {
  expect(covers(notes(["0.5.0", "x"]), "0.5.0")).toBe(true);
  expect(covers(notes(["0.5.0", "x"]), "0.6.0")).toBe(false);
  expect(covers("## [0.5.0] - 2026-01-02\n### Added\n", "0.5.0")).toBe(false);
  expect(covers(null, "0.5.0")).toBe(false);
});

describe("releasesToShow", () => {
  const builtIn = notes(["0.4.0", "built in"], ["0.3.0", "old"]);
  const brief = (found: string | null, news: string | null) =>
    releasesToShow(builtIn, "0.4.0", found, news).map((r) => [
      r.version,
      r.status,
      r.sections[0].items[0][0].text,
    ]);
  const installed = [
    ["0.4.0", "installed", "built in"],
    ["0.3.0", null, "old"],
  ];

  test("puts every version up to the one found on top", () => {
    const news = notes(["0.7.0", "g"], ["0.6.0", "f"], ["0.5.0", "e"], ["0.4.0", "changed"]);
    expect(brief("0.6.0", news)).toEqual([
      ["0.6.0", "available", "f"],
      ["0.5.0", "available", "e"],
      ...installed,
    ]);
  });

  test("shows the built-in versions without an update or without notes", () => {
    expect(brief(null, null)).toEqual(installed);
    expect(brief("0.5.0", null)).toEqual(installed);
    expect(brief(null, notes(["0.5.0", "e"]))).toEqual(installed);
  });
});

// What the app shows is this file, so a mistake in it has to stop a release.
// See RELEASING.md for its shape.
describe("CHANGELOG.md", () => {
  // The changes since the last release follow the same rules.
  const checked = changelog.replace(/^## \[Unreleased\]\s*$/m, "## [9999.0.0] - 9999-12-31");
  const releases = parseChangelog(checked);

  test("has a section for the current version", () => {
    expect(covers(changelog, conf.version)).toBe(true);
  });

  test("has only lines the app understands", () => {
    const skipped: string[] = [];
    parseChangelog(checked, (line) => skipped.push(line));
    expect(skipped).toEqual([]);
    expect(releases).toHaveLength(checked.match(/^## /gm)!.length);
  });

  test("has real dates, and changes under every heading", () => {
    for (const { version, date, sections } of releases) {
      expect(new Date(date).toISOString().slice(0, 10), version).toBe(date);
      for (const { kind, items } of sections) {
        expect(items.length, `${version} ${kind}`).toBeGreaterThan(0);
      }
    }
  });

  test("has each version once, newest first", () => {
    for (let i = 1; i < releases.length; i++) {
      const [newer, older] = [releases[i - 1].version, releases[i].version];
      expect(compareVersions(newer, older), `${newer} above ${older}`).toBeGreaterThan(0);
    }
  });

  test("leaves no Markdown signs in the text", () => {
    const parts = releases.flatMap((r) => r.sections.flatMap((s) => s.items.flat()));
    expect(parts.filter((p) => /\*\*|`|\]\(/.test(p.text))).toEqual([]);
  });
});
