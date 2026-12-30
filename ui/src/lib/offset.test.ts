import { describe, expect, test } from "vitest";
import { parseOffset } from "./offset";

describe("parseOffset", () => {
  test.each([
    ["0", 0],
    ["120", 120],
    [" 8 ", 8],
    ["2000", 2000],
  ])("accepts %j", (text, dip) => {
    expect(parseOffset(text)).toBe(dip);
  });

  test.each(["", " ", "-1", "1.5", "2001", "abc", "1e3"])("refuses %j", (text) => {
    expect(parseOffset(text)).toBeNull();
  });
});
