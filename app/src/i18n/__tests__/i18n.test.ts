import { effect } from "nsh";
import { setLocale } from "nsh/i18n";
import { describe, expect, test } from "nsh/test";
import { prefs } from "../../store/devicePrefs";
import { fmt, i18nReady, language, languages, t, translate } from "..";
import { matchLanguage } from "../match";

const tags = languages.map((entry) => entry.tag);
/** 2026-12-24 12:00 本地时间。 */
const NOON = new Date(2026, 11, 24, 12).getTime() / 1000;

/** 选定语言，并等到它的词典载入。 */
async function use(tag: string): Promise<void> {
  const loaded = new Promise<void>((resolve) => {
    effect(() => {
      if (language() === tag) resolve();
    });
  });
  await prefs.set("mobile.locale", tag);
  await loaded;
}

describe("选语言", () => {
  test("中文先看文字再看地区", () => {
    expect(matchLanguage(["zh-Hans-HK"], tags)).toBe("zh");
    expect(matchLanguage(["zh-HK"], tags)).toBe("zh-TW");
    expect(matchLanguage(["zh-Hant-CN"], tags)).toBe("zh-TW");
    expect(matchLanguage(["zh-SG"], tags)).toBe("zh");
  });

  test("没有该地区时用同一语言的其他地区，再没有才看下一个首选语言", () => {
    expect(matchLanguage(["pt-PT"], tags)).toBe("pt-BR");
    expect(matchLanguage(["pt_br"], tags)).toBe("pt-BR");
    expect(matchLanguage(["sv-SE", "de-AT"], tags)).toBe("de");
    expect(matchLanguage(["sv-SE"], tags)).toBe("en");
    expect(matchLanguage([], tags)).toBe("en");
  });
});

describe("手机与应用的语言不同", () => {
  test("手机是德语、应用选中文：日期和数字仍是中文写法", async () => {
    setLocale("de-DE");
    try {
      await use("zh");
      // 没有写明语言时确实是德语的写法。
      expect((1234.5).toLocaleString()).toBe("1.234,5");
      expect(fmt.date(NOON)).toBe("2026年12月24日");
      expect(fmt.relative(NOON - 30 * 86_400, NOON)).toBe("2026年11月24日");
      expect(fmt.dateTime(NOON)).toBe("2026-12-24 12:00:00");
      expect([fmt.bytes(1536), fmt.speed(1536), fmt.duration(5400)]).toEqual(["1.5\u00a0KB", "1.5\u00a0KB/s", "1.5\u00a0小时"]);
    } finally {
      setLocale(null);
    }
  });
});

describe("文字", () => {
  test("切换语言立即生效", async () => {
    await i18nReady;
    await use("zh");
    expect(t("cancel")).toBe("取消");
    await use("en");
    expect(t("cancel")).toBe("Cancel");
  });

  test("代入中文时不留空格，代入字母和数字时保留", async () => {
    await use("zh");
    expect(t("appSettingsHost", { host: "本机" })).toBe("本机的下载设置");
    expect(t("appSettingsHost", { host: "书房 NAS" })).toBe("书房 NAS 的下载设置");
    expect(t("appHashRecognized", { name: "哈希" })).toBe("已认出是哈希");
    expect(t("etaSeconds", { n: 5 })).toBe("5 秒");
  });

  test("代入的内容不会被再次展开，缺的参数原样保留", async () => {
    await use("zh");
    expect(t("etaSeconds", { n: "{n}{name}" })).toBe("{n}{name} 秒");
    expect(t("etaSeconds", { name: "x" })).toBe("{n} 秒");
    expect(translate("noSuchKey")).toBe("noSuchKey");
  });
});

describe("数值与时间", () => {
  test("速度单位跟随偏好，文件大小不变", async () => {
    await prefs.set("mobile.speed_unit", "bits");
    expect(fmt.speed(1_000_000)).toBe("8\u00a0Mbps");
    expect(fmt.speed(187_500)).toBe("1.5\u00a0Mbps");
    expect(fmt.speed(0)).toBe("0\u00a0bps");
    expect(fmt.bytes(1_048_576)).toBe("1.0\u00a0MB");

    await prefs.set("mobile.speed_unit", "bytes");
    expect(fmt.speed(1_048_576)).toBe("1.0\u00a0MB/s");
    expect(fmt.speedParts(0)).toEqual({ value: "0", unit: "B/s" });

    await prefs.set("appearance.file_size_units", "iec");
    expect(fmt.speed(1_048_576)).toBe("1.0\u00a0MiB/s");
    await prefs.set("appearance.file_size_units", null);
  });

  test("时长按秒、分、时分档", async () => {
    await use("zh");
    expect(fmt.duration(59.9)).toBe("59\u00a0秒");
    expect(fmt.duration(60)).toBe("1\u00a0分钟");
    expect(fmt.duration(5400)).toBe("1.5\u00a0小时");
    expect(fmt.duration(3 * 86_400)).toBe("72.0\u00a0小时");
  });

  test("剩余时间超过一天不再写具体数值", async () => {
    await use("zh");
    expect(fmt.eta(5400)).toBe("1.5\u00a0小时");
    expect(fmt.eta(86_401)).toBe("超过 1 天");
  });

  test("相对时间超过一周改显示日期", async () => {
    await use("zh");
    expect(fmt.relative(NOON - 30, NOON)).toBe("刚刚");
    expect(fmt.relative(NOON - 6 * 86_400, NOON)).toBe("6 天前");
    expect(fmt.relative(NOON, NOON + 7 * 86_400)).toBe("2026年12月24日");
  });

  test("没有语言数据时用数字日期，不混入英文", async () => {
    await use("uk");
    expect(fmt.date(NOON)).toBe("2026-12-24");
    await use("de");
    expect(fmt.date(NOON)).toBe("24. Dez. 2026");
  });
});
