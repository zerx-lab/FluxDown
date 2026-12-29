import { describe, expect, test } from "nsh/test";
import { insertedLength } from "../formLinks";
import { linksIn } from "../linksIn";
import { clean, onlyLinks, recognize, tidy, withoutSecrets } from "../recognize";
import { openSheet, openWith, settle, sheetGone } from "./harness";
import cases from "./text-links.json";

const read = (text: string) => recognize({ text, literalUrls: new Set() });
const urlsOf = (text: string) => read(text).entries.map((entry) => entry.url);

/** 取几次里最快的，不受别的进程影响。 */
const fastest = (run: () => void) => Math.min(...Array.from({ length: 5 }, () => {
  const started = performance.now();
  run();
  return performance.now() - started;
}));

describe("一行文字里的链接（与两端外壳同一组用例）", () => {
  for (const { name, text, links, rest } of cases) {
    test(name, () => {
      expect(linksIn(clean(text))).toEqual({ links, rest });
    });
  }
});

describe("一行里的几千条链接", () => {
  const LINK_COUNT = 5000;
  const repeat = (write: (index: number) => string, separator: string) => Array.from({ length: LINK_COUNT }, (_, index) => write(index)).join(separator);
  for (const [name, text, count] of [
    ["逗号连着写", repeat((index) => `https://files.example/p/${index}.bin`, ","), LINK_COUNT],
    ["单引号包着连着写", repeat((index) => `'https://files.example/p/${index}.bin'`, ""), LINK_COUNT],
    ["都在一个不支持的网址里", `sftp://a.example/${repeat((index) => `https://files.example/${index}`, ",")}`, 0],
    ["没有写完的 ed2k", repeat((index) => `ed2k://|file|${index}`, " "), undefined],
    ["后面跟着中文标点", repeat((index) => `https://files.example/p/${index}`, "，"), LINK_COUNT],
  ] as const) {
    test(`${name}：1 秒内取完`, () => {
      expect(fastest(() => linksIn(text))).toBeLessThan(1000);
      if (count !== undefined) expect(linksIn(text).links.length).toBe(count);
    });
  }

  test("很长的一条链接完整取出", () => {
    const url = `https://a.example/${"a,b;".repeat(50_000)}1.zip`;
    expect(linksIn(url).links[0]!.length).toBe(url.length);
  });
});

describe("输入框里的文字", () => {
  test("没有用上的文字单独说明，带着原文", () => {
    const { entries, issues } = read("https://files.example/My Holiday Video.mp4\nhttps://a.example/1.zip");
    expect(entries.map((entry) => entry.url)).toEqual(["https://files.example/My", "https://a.example/1.zip"]);
    expect(issues).toEqual([{ text: "Holiday Video.mp4", reason: "unused", scheme: "" }]);
  });

  test("# 后面紧跟话题、同一行有链接：取出链接，话题写明没有用上", () => {
    const { entries, issues } = read("#电影推荐 https://a.example/1.zip\n#下载# https://a.example/2.zip");
    expect(entries.map((entry) => entry.url)).toEqual(["https://a.example/1.zip", "https://a.example/2.zip"]);
    expect(issues.map(({ text, reason }) => [text, reason])).toEqual([["#电影推荐", "unused"], ["#下载#", "unused"]]);
  });

  test("注释照旧跳过", () => {
    for (const line of ["# 说明 https://a.example/1.zip", "#https://a.example/1.zip", "#magnet:?xt=urn:btih:abc", "#电影推荐", "## 备用 https://a.example/1.zip"]) {
      const { entries, issues } = read(line);
      expect([line, entries.length, issues.length]).toEqual([line, 0, 0]);
    }
  });

  test("选项行、编号范围与重复照旧", () => {
    const { entries, repeated } = read("https://a.example/f[1-2].zip\nhttps://a.example/x\n  out=y.zip\nhttps://a.example/x");
    expect(entries.map(({ url, fileName }) => [url, fileName])).toEqual([
      ["https://a.example/f1.zip", ""],
      ["https://a.example/f2.zip", ""],
      ["https://a.example/x", "y.zip"],
    ]);
    expect(repeated).toBe(0);
    expect(read("https://a.example/x\nhttps://a.example/x").repeated).toBe(1);
  });

  test("命令引号里的地址不按文字的规则截断", () => {
    const { text, literal } = tidy("curl 'https://a.example/你好，世界).zip' -b 'sid=1'");
    expect(recognize({ text, literalUrls: new Set(literal) }).entries[0]!.url).toBe("https://a.example/你好，世界).zip");
  });

  test("不能下载的命令里，请求头中的网址不算链接", () => {
    const text = "curl 'https://a.example/x' \\\n  -H 'Referer: https://b.example/' \\\n  --data 'a=1'";
    expect(urlsOf(text)).toEqual([]);
    expect(read(text).issues.map((issue) => issue.reason)).toEqual(["sendsData"]);
  });

  test("自动读剪贴板时，带着别的文字就不填", () => {
    expect(onlyLinks("https://a.example/1.zip\nhttps://b.example/2.zip")).toBe(true);
    expect(onlyLinks("https://a.example/1.zip，密码 123")).toBe(false);
  });

  test("成片的空白不会拖慢识别", () => {
    const spent = fastest(() => {
      read(`https://a.example/1.zip${" ".repeat(20000)}x\n${" ".repeat(20000)}y${" ".repeat(20000)}z`);
      read(`https://a.example/${")".repeat(20000)}`);
    });
    expect(spent).toBeLessThan(500);
  });
});

describe("存草稿的写法", () => {
  test("不能下载的命令只留网址与方法，仍然认得出不能下载", () => {
    const { text, trimmed } = withoutSecrets("curl 'https://a.example/x?q=1' -H 'Authorization: Bearer top' -b 'sid=s' -u 'me:pw' --data 'token=t'");
    expect(text).toBe("curl 'https://a.example/x?q=1' -X POST");
    expect(trimmed).toBe(true);
    expect(read(text).issues.map((issue) => issue.reason)).toEqual(["sendsData"]);
    expect(withoutSecrets(text)).toEqual({ text, literal: [], trimmed: false });
  });

  test("认不出的命令里有登录信息时只留链接", () => {
    const { text, trimmed } = withoutSecrets("wget --header='Cookie: sid=s' https://a.example/1.zip\nhttps://b.example/My File.zip");
    expect(text).toBe("https://a.example/1.zip\nhttps://b.example/My File.zip");
    expect(trimmed).toBe(true);
  });

  for (const [name, input] of [
    ["能下载的命令还原样留在输入框里", "curl 'https://a.example/1.zip' -b 'sid=LEAK' -H 'Authorization: Bearer LEAK' -u 'me:LEAK'"],
    ["命令接在别的文字后面", "https://a.example/1.zipcurl 'https://a.example/2.zip' -b 'sid=LEAK' --data 'LEAK'"],
    ["命令前有别的词", "sudo curl 'https://a.example/1.zip' -b 'sid=LEAK' -u 'me:LEAK'"],
    ["断开的续行", "curl 'https://a.example/1.zip'\n  -b 'sid=LEAK'\n  --data-raw 'pin=LEAK'"],
    ["选项整个写在引号里", 'aria2c "--header=X-Key: LEAK" -i list.txt'],
    ["注释掉的命令", "https://a.example/1.zip\n# curl 'https://a.example/x' -H 'X-Key: LEAK'"],
    ["数据里有换行", "curl 'https://a.example/x' --data 'a=1\nb=LEAK\n' -b 'sid=LEAK'"],
    ["数据写成 $'...' 与 = 两种", "curl 'https://a.example/x' --data-raw $'k=\\'LEAK' --data=LEAK -H 'Authorization: Bearer LEAK'"],
    ["引号没有写完", "curl 'https://a.example/x' --data 'LEAK"],
  ] as const) {
    test(`不留登录信息与数据：${name}`, () => {
      const { text, literal, trimmed } = withoutSecrets(input);
      expect(JSON.stringify([text, literal])).not.toContain("LEAK");
      expect(trimmed).toBe(true);
    });
  }

  test("没有链接的 aria2c 命令去掉选项", () => {
    expect(withoutSecrets("aria2c -i list.txt --header='Cookie: sid=s'").text).toBe("aria2c");
  });
});

describe("在面板里", () => {
  test("粘贴一句话：两条都列出来，原文还在", async () => {
    const sentence = "先下 https://a.example/1.zip 再下 https://b.example/2.zip";
    const opened = await openWith(sentence);
    expect(opened.app.value("id:new-input")).toBe(sentence);
    expect(opened.says("2 个链接")).toBe(true);
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    expect(opened.requests().flatMap(({ items }) => items.map((item) => item.url)).sort()).toEqual(["https://a.example/1.zip", "https://b.example/2.zip"]);
  });

  test("移除句子里的一条，另一条留下", async () => {
    const opened = await openWith("先下 https://a.example/1.zip 再下 https://b.example/2.zip");
    await opened.app.press("role:button[移除「1.zip」]");
    await settle(opened);
    expect(opened.app.value("id:new-input")).toBe("https://b.example/2.zip");
  });

  test("数字范围太大：说明要缩小范围，不能提交", async () => {
    const opened = await openWith("https://a.example/f[1-5000].zip");
    await opened.until("请缩小范围后再提交");
    expect(opened.app.enabled("id:new-start-button")).toBe(false);
  });

  test("是不是粘贴按这次插入的字数算，全选后换成更短的内容也算", () => {
    const long = `https://files.example/${"long/".repeat(40)}a.zip`;
    expect(insertedLength(long, "curl 'https://a.example/1.zip'")).toBeGreaterThan(12);
    expect(insertedLength(long, `${long}x`)).toBe(1);
    expect(insertedLength(long, long.slice(0, -5))).toBe(0);
    expect(insertedLength("aaa", "aaaa")).toBe(1);
  });

  test("不能下载的命令进草稿前去掉登录信息，恢复时说明", async () => {
    const opened = await openWith("curl 'https://a.example/x' -H 'Authorization: Bearer secret-token' -u 'me:secret-pw' --data 'secret-data'");
    await opened.app.press("role:button[关闭]");
    await sheetGone(opened);
    await opened.app.clock!.runFor(2000);
    expect(JSON.stringify(opened.fake.argsOf("prefs.set"))).not.toContain("secret");
    await openSheet(opened);
    expect(opened.app.value("id:new-input")).toBe("curl 'https://a.example/x' -X POST");
    await opened.until("没有存入草稿");
  });
});
