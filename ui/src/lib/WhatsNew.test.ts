// @vitest-environment jsdom
import { render, screen } from "@testing-library/svelte";
import { expect, test } from "vitest";
import conf from "../../../app/tauri.conf.json";
import WhatsNew from "./WhatsNew.svelte";

const NOTES = "## [99.0.0] - 2099-01-02\n\n### Added\n\n- <img src=x> and [a link](https://x.test), **bold**, `code`.\n";

const versions = () => screen.getAllByRole("heading", { level: 3 }).map((h) => h.textContent);

test("shows the built-in notes without update state", async () => {
  await render(WhatsNew, { version: conf.version, found: null, notes: null });
  expect(screen.getByRole("heading", { level: 2 }).textContent).toBe("What's new");
  expect(versions()[0]).toBe(conf.version);
  expect(screen.getAllByText("Installed")).toHaveLength(1);
  expect(screen.queryByText("Available")).toBeNull();
  expect(screen.getAllByRole("listitem").length).toBeGreaterThan(5);
});

test("puts a new version on top", async () => {
  await render(WhatsNew, { version: conf.version, found: "99.0.0", notes: NOTES });
  expect(versions().slice(0, 2)).toEqual(["99.0.0", conf.version]);
  expect(screen.getAllByText("Available")).toHaveLength(1);
});

test("shows HTML and links in the notes as text", async () => {
  await render(WhatsNew, { version: conf.version, found: "99.0.0", notes: NOTES });
  expect(screen.getAllByRole("listitem")[0].textContent).toBe("<img src=x> and a link, bold, code.");
  expect(document.querySelector("img")).toBeNull();
  // A link would take the settings window itself to that page.
  expect(document.querySelector("a")).toBeNull();
});

test("the title gets the focus", async () => {
  await render(WhatsNew, { version: conf.version, found: null, notes: null });
  expect(document.activeElement).toBe(screen.getByRole("heading", { level: 2 }));
});
