import { expect, test } from "nsh/test";
import { axisMax } from "../scale";

const KB = 1024;
const MB = 1024 * KB;

test("纵轴上限是不小于峰值的整刻度", () => {
  expect(axisMax(12.4 * MB)).toBe(15 * MB);
  expect(axisMax(15 * MB)).toBe(15 * MB);
  expect(axisMax(1000 * MB)).toBe(1024 * MB);
  expect(axisMax(1024 * MB + 1)).toBe(1.5 * 1024 * MB);
});

test("没有速度时仍有可画的上限", () => {
  expect(axisMax(0)).toBe(KB);
});
