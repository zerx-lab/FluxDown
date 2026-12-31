import { describe, expect, test } from "bun:test";
import { NEW_YEAR_UNTIL, SEASON, resolveTheme } from "../src/lib/site-theme";

const during = Date.parse("2027-01-03T23:59:59+08:00");
const after = Date.parse("2027-01-04T00:00:00+08:00");

describe("resolveTheme", () => {
  test("新年期间默认新年主题,以前的选择不拦截", () => {
    expect(resolveTheme(null, null, during, true)).toBe("newyear");
    expect(resolveTheme("light", null, during, true)).toBe("newyear");
  });

  test("期间手动切换过则以选择为准", () => {
    expect(resolveTheme("light", SEASON, during, false)).toBe("light");
    expect(resolveTheme("dark", SEASON, during, true)).toBe("dark");
  });

  test("1 月 4 日零点(北京时间)恢复原选择或跟随系统", () => {
    expect(NEW_YEAR_UNTIL).toBe(after);
    expect(resolveTheme("light", null, after, false)).toBe("light");
    expect(resolveTheme(null, null, after, true)).toBe("light");
    expect(resolveTheme(null, null, after, false)).toBe("dark");
  });

  test("过期后手动选中的新年主题仍然有效", () => {
    expect(resolveTheme("newyear", SEASON, after, true)).toBe("newyear");
  });
});
