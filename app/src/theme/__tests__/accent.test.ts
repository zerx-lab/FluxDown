import { describe, expect, test } from "nsh/test";
import manifest from "../../../nsh.json";
import { ACCENT_PRESETS, type Accent, customAccent, decodeAccent, deriveAccent, encodeAccent, presetAccent } from "../accent";
import { contrast, mix, parseHex, toOklch } from "../color";

const vars = manifest.theme.cssVars;
/** 预设之外再取几种难处理的颜色：很亮、很暗、无彩、低彩度。 */
const extremes: Accent[] = [0xffeb3b, 0x00e5ff, 0xffffff, 0x000000, 0x0b1f4b, 0x808080].map(customAccent);
const derived = [...ACCENT_PRESETS.filter((p) => p.scheme !== "blue"), ...extremes];

describe("强调色派生", () => {
  for (const appearance of ["light", "dark"] as const) {
    test(`${appearance}:按钮文字与图形在全部底色上都够清楚`, () => {
      for (const accent of derived) {
        const tokens = deriveAccent(accent)[appearance];
        const primary = parseHex(tokens.primary);
        const grounds = [vars[appearance].background, vars[appearance].card, vars[appearance].raised, tokens["primary-soft"]];
        for (const ground of grounds) expect(contrast(primary, parseHex(ground))).toBeGreaterThanOrEqual(4.5);
        expect(contrast(primary, parseHex(tokens["primary-foreground"]))).toBeGreaterThanOrEqual(4.5);
      }
    });
  }

  test("为达标而改明度时色相不变", () => {
    for (const { scheme, rgb } of ACCENT_PRESETS) {
      if (scheme === "blue") continue;
      const seed = toOklch(rgb).h;
      for (const tokens of Object.values(deriveAccent({ scheme, rgb }))) {
        const turn = Math.abs(toOklch(parseHex(tokens.primary)).h - seed);
        expect(Math.min(turn, Math.PI * 2 - turn)).toBeLessThan(0.08);
      }
    }
  });

  test("默认蓝使用设计稿的令牌", () => {
    expect(deriveAccent(presetAccent("blue")).light.primary).toBe(vars.light.primary);
    expect(deriveAccent(presetAccent("blue")).dark.primary).toBe(vars.dark.primary);
  });
});

test("文件大类的颜色在卡片上自己的 15% 淡底里看得清", () => {
  for (const appearance of ["light", "dark"] as const) {
    const card = parseHex(vars[appearance].card);
    const kinds = Object.entries(vars[appearance]).filter(([name]) => name.startsWith("kind-"));
    expect(kinds).toHaveLength(6);
    for (const [, hex] of kinds) expect(contrast(parseHex(hex), mix(parseHex(hex), card, 0.15))).toBeGreaterThanOrEqual(3);
  }
});

describe("线上编码", () => {
  test("PC 不认识的预设写成 custom,读回仍是原预设", () => {
    for (const { scheme } of ACCENT_PRESETS) {
      const wire = encodeAccent(presetAccent(scheme));
      expect(["blue", "green", "violet", "rose", "custom"]).toContain(wire["appearance.color_scheme"]);
      expect(decodeAccent(wire["appearance.color_scheme"], wire["appearance.custom_color"])).toEqual(presetAccent(scheme));
    }
  });

  test("自定义色是无符号 ARGB", () => {
    const wire = encodeAccent(customAccent(0x112233));
    expect(wire["appearance.custom_color"]).toBe(0xff112233);
    expect(decodeAccent("custom", 0xff112233)).toEqual({ scheme: "custom", rgb: 0x112233 });
  });

  test("缺失、未知方案、没有颜色的 custom 都保持本机当前值", () => {
    expect(decodeAccent(undefined, undefined)).toBeNull();
    expect(decodeAccent("teal", 0xff112233)).toBeNull();
    expect(decodeAccent("custom", undefined)).toBeNull();
  });
});
