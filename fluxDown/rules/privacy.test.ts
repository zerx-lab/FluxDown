import { describe, expect, test } from "bun:test";
import { isSensitiveName, looksLikeCredential, scanUrls, sensitiveParams, urlPrivacy } from "./privacy";

describe("isSensitiveName", () => {
  test("整名 / 分词 / 驼峰命中", () => {
    for (const name of ["token", "access_token", "X-Amz-Signature", "apiKey", "sessionId", "Authorization", "client-secret"]) {
      expect(isSensitiveName(name)).toBe(true);
    }
  });

  test("单词形态的「前缀 + 凭据词」与 CDN 防盗链参数命中", () => {
    for (const name of ["usersig", "wssecret", "authtoken", "accesskey", "secretkey", "wssign", "oauth", "upsig", "vkey", "authkey", "hdnts", "hdntl", "hdnea"]) {
      expect(isSensitiveName(name)).toBe(true);
    }
  });

  test("普通单词不误伤", () => {
    for (const name of ["monkey", "turkey", "hockey", "design", "assign", "resign", "keyword", "signal", "quality", "format", "t", "tokens", "author"]) {
      expect(isSensitiveName(name)).toBe(false);
    }
  });

  test("后缀前的部分过长不算「前缀 + 凭据词」", () => {
    expect(isSensitiveName("abcdefghijklmnopkey")).toBe(false);
    expect(isSensitiveName("abcdefghijklkey")).toBe(true);
  });
});

describe("looksLikeCredential", () => {
  test("token 形态：≥ 12 位、JWT、含 + / = * ~ 的 base64 / Akamai 值", () => {
    expect(looksLikeCredential("9f8e7d6c5b4a39281716")).toBe(true);
    expect(looksLikeCredential("eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.abc")).toBe(true);
    expect(looksLikeCredential("st=1700000000~exp=1700003600~acl=/*~hmac=0a1b2c3d4e5f")).toBe(true);
  });

  test("`+` 是 base64 字符：不能先换成空格再判断", () => {
    expect(looksLikeCredential("abc+def/ghi=jklmnop")).toBe(true);
    expect(looksLikeCredential("Zm9v+YmFy+YmF6+cXV4")).toBe(true);
  });

  test("百分号编码的值按解码后的文本判断", () => {
    expect(looksLikeCredential("Zm9vYmFy%2BYmF6%2FcXV4%3D")).toBe(true);
    expect(looksLikeCredential("%3CAbCdEfGhIjKlMn%3E")).toBe(false);
    expect(looksLikeCredential("%7Btoken%7D")).toBe(false);
    // 非法转义：按原文判断，不抛错
    expect(looksLikeCredential("abcdefghijkl%zz")).toBe(false);
    expect(looksLikeCredential("abcdefghijklmnop%")).toBe(false);
  });

  test("占位值与短值放行", () => {
    for (const value of ["", "x", "xxxxxxxxxxxxxxxx", "<token>", "{token}", "${TOKEN}", "123456", "your-api-key-here", "aaaaaaaaaaaaaaaa"]) {
      expect(looksLikeCredential(value)).toBe(false);
    }
  });
});

describe("sensitiveParams / urlPrivacy / scanUrls", () => {
  test("query 与 fragment 里的凭据参数名；重复只报一次", () => {
    expect(sensitiveParams("https://a.com/v.mp4?token=9f8e7d6c5b4a39281716&token=9f8e7d6c5b4a39281716&t=1")).toEqual(["token"]);
    expect(sensitiveParams("https://a.com/v.mp4#password=Tr0ub4dor3xhorse")).toEqual(["password"]);
    expect(sensitiveParams("https://a.com/v.mp4?quality=1080p&monkey=abcdefghijklmnopqrstuvwxyz")).toEqual([]);
  });

  test("userinfo 判定", () => {
    expect(urlPrivacy("https://u:p@a.com/x").credentials).toBe(true);
    expect(urlPrivacy("https://a.com/x@y").credentials).toBe(false);
  });

  test("scanUrls 递归取出嵌套字符串里的 http(s) 地址", () => {
    const seen: string[] = [];
    scanUrls({ a: ["see https://a.com/1?x=1 and http://b.com/2"], b: { c: "https://c.com/3" }, d: 5, e: null }, (u) => seen.push(u));
    expect(seen).toEqual(["https://a.com/1?x=1", "http://b.com/2", "https://c.com/3"]);
  });
});
