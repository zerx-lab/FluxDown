import { expect, test } from "bun:test";
import { accepts } from "./policy";

test("rejects deployment targets above each architecture's floor", () => {
  expect(accepts(0x000a0f07, 0x000a0f07, [])).toBe(true);
  expect(accepts(0x000a0f08, 0x000a0f07, [])).toBe(false);
  expect(accepts(0x000b0000, 0x000b0000, [])).toBe(true);
  expect(accepts(0x000b0001, 0x000b0000, [])).toBe(false);
});

test("compares packed versions as unsigned numbers", () => {
  expect(accepts(0x7fffffff, 0x80000000, [])).toBe(true);
  expect(accepts(0x80000000, 0x7fffffff, [])).toBe(false);
});

test("allows unavailable weak imports but rejects an unavailable strong import anywhere", () => {
  const availableImports = [
    { weak: true, available: false },
    { weak: false, available: true },
    { weak: true, available: true },
  ];
  const missingStrong = { weak: false, available: false };
  expect(accepts(0x000a0f07, 0x000a0f07, availableImports)).toBe(true);
  for (let index = 0; index <= availableImports.length; index++) {
    const combined = availableImports.toSpliced(index, 0, missingStrong);
    expect(accepts(0x000a0f07, 0x000a0f07, combined)).toBe(false);
    expect(accepts(0x000b0000, 0x000b0000, combined)).toBe(false);
  }
});
