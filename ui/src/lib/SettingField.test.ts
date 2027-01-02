// @vitest-environment jsdom
import { fireEvent, render, screen } from "@testing-library/svelte";
import { expect, test, vi } from "vitest";
import type { SettingField as Field } from "../api";
import { checkField, toFormModel, type FormValue } from "./form";
import SettingField from "./SettingField.svelte";

const day: Field = { key: "day", label: "Day", kind: "date", default: null, options: [], required: false };

/** The date field, with the value it holds as the parent would keep it. */
function mount(stored: string | null) {
  const oncommit = vi.fn();
  const edits: FormValue[] = [];
  const props = (value: FormValue) => ({
    field: toFormModel([day], { day: stored })[0],
    value,
    error: null,
    saved: false,
    oncommit,
    oninput: (v: FormValue) => {
      edits.push(v);
      void view.rerender(props(v));
    },
  });
  const view = render(SettingField, props(stored ?? ""));
  const input = screen.getByLabelText("Day") as HTMLInputElement;
  return { input, edits, oncommit, rerender: (v: FormValue) => view.rerender(props(v)) };
}

/** As the browser has it while only part of the date is there: no value, but not empty. */
function half(input: HTMLInputElement, on: boolean) {
  if (on) input.value = "";
  Object.defineProperty(input, "validity", { configurable: true, value: { badInput: on } });
}

test("a date is picked with the date field of the browser", () => {
  const { input } = mount("2027-07-15");
  expect(input.type).toBe("date");
  expect(input.value).toBe("2027-07-15");
});

test("a date from the calendar is saved at once", async () => {
  const { input, edits, oncommit } = mount(null);
  await fireEvent.input(input, { target: { value: "2027-07-15" } });
  expect(edits).toEqual(["2027-07-15"]);
  expect(oncommit).toHaveBeenCalledTimes(1);
});

test("a typed date waits for Enter or for the field to lose focus", async () => {
  const { input, edits, oncommit } = mount("2027-07-15");
  await fireEvent.keyDown(input, { key: "2" });
  await fireEvent.input(input, { target: { value: "0002-07-15" } });
  await fireEvent.keyUp(input, { key: "2" });
  await fireEvent.keyDown(input, { key: "8" });
  await fireEvent.input(input, { target: { value: "2028-07-15" } });
  await fireEvent.keyUp(input, { key: "8" });
  expect(edits).toEqual(["0002-07-15", "2028-07-15"]);
  expect(oncommit).not.toHaveBeenCalled();
  await fireEvent.keyDown(input, { key: "Enter" });
  expect(oncommit).toHaveBeenCalledTimes(1);
  await fireEvent.blur(input);
  expect(oncommit).toHaveBeenCalledTimes(2);
});

test("a calendar opened with the keyboard saves its date at once", async () => {
  const { input, oncommit } = mount(null);
  // The calendar takes the focus, so the key never comes up here.
  await fireEvent.keyDown(input, { key: "ArrowDown", altKey: true });
  await fireEvent.input(input, { target: { value: "2027-07-15" } });
  expect(oncommit).toHaveBeenCalledTimes(1);
});

test("a half typed date is refused, not taken for an empty one", async () => {
  const { input, edits } = mount("2027-07-15");
  const write = vi.spyOn(input, "value", "set");
  await fireEvent.keyDown(input, { key: "Backspace" });
  half(input, true);
  write.mockClear();
  await fireEvent.input(input);
  expect(edits).toHaveLength(1);
  expect(checkField(day, edits[0])).toMatch(/date/);
  // Writing to the field would throw away what is typed.
  expect(write).not.toHaveBeenCalled();
});

test("half a date in an empty field is refused when the field loses focus", async () => {
  // The browser says nothing until then: the value was and is empty.
  const { input, edits, oncommit } = mount(null);
  half(input, true);
  await fireEvent.blur(input);
  expect(edits).toHaveLength(1);
  expect(checkField(day, edits[0])).toMatch(/date/);
  expect(oncommit).toHaveBeenCalledTimes(1);
});

test("finishing a half typed date, or clearing it, is an edit again", async () => {
  const { input, edits } = mount(null);
  half(input, true);
  await fireEvent.blur(input);
  half(input, false);
  await fireEvent.input(input, { target: { value: "2027-07-15" } });
  await fireEvent.input(input, { target: { value: "" } });
  expect(edits.slice(1)).toEqual(["2027-07-15", ""]);
});

test("leaving the field untouched edits nothing", async () => {
  const { input, edits } = mount("2027-07-15");
  await fireEvent.blur(input);
  expect(edits).toEqual([]);
});

test("the default is shown once a cleared date is saved", async () => {
  const { input, rerender } = mount("2027-07-15");
  await fireEvent.input(input, { target: { value: "" } });
  await rerender("2030-01-01");
  expect(input.value).toBe("2030-01-01");
});
