import { describe, expect, test } from "bun:test";
import { gateSniffShare, interpretShareReply, parseIssues, parseShareResult, parseSharesList } from "./sniff-share";

const ALL = ["sniff_rule_share", "sniff_rule_shares", "sniff_rule_withdraw"];

describe("gateSniffShare", () => {
  test("远程模式与 Android 没有本机通道：desktop_required", () => {
    const caps = { connected: true, actions: ALL };
    expect(gateSniffShare({ action: "sniff_rule_share", android: false, remoteMode: "always", caps })?.code).toBe("desktop_required");
    expect(gateSniffShare({ action: "sniff_rule_shares", android: true, remoteMode: "off", caps })?.code).toBe("desktop_required");
  });

  test("桌面端已连接但没有该动作 = 版本过旧", () => {
    const caps = { connected: true, actions: ["download", "sniff_rule_shares"] };
    expect(gateSniffShare({ action: "sniff_rule_share", android: false, remoteMode: "off", caps })?.code).toBe("host_outdated");
    expect(gateSniffShare({ action: "sniff_rule_shares", android: false, remoteMode: "fallback", caps })).toBeNull();
  });

  test("已连接但动作清单为空 / 未知：放行，由桌面端的 unknown action 应答判定", () => {
    const caps = { connected: true, actions: [] };
    expect(gateSniffShare({ action: "sniff_rule_share", android: false, remoteMode: "off", caps })).toBeNull();
    expect(gateSniffShare({ action: "sniff_rule_withdraw", android: false, remoteMode: "off", caps })).toBeNull();
  });

  test("未连接：分享允许拉起桌面端，列表 / 撤回不拉起所以直接不可达", () => {
    const caps = { connected: false, actions: [] };
    expect(gateSniffShare({ action: "sniff_rule_share", android: false, remoteMode: "off", caps })).toBeNull();
    expect(gateSniffShare({ action: "sniff_rule_shares", android: false, remoteMode: "off", caps })?.code).toBe("host_unavailable");
    expect(gateSniffShare({ action: "sniff_rule_withdraw", android: false, remoteMode: "off", caps })?.code).toBe("host_unavailable");
  });
});

describe("interpretShareReply", () => {
  const parse = (data: unknown) => (data === "ok" ? 1 : null);

  test("失败优先取桌面端给的稳定代码，并带上检查问题", () => {
    const reply = interpretShareReply(
      {
        success: false,
        message: "检查未通过",
        data: { code: "sniff_rule_check_failed", issues: [{ code: "sample_no_effect", message: "x", sample: "https://a/1", localRuleId: "local.a" }, { nope: 1 }] },
      },
      parse,
      false,
    );
    expect(reply).toEqual({
      ok: false,
      code: "sniff_rule_check_failed",
      message: "检查未通过",
      issues: [{ code: "sample_no_effect", message: "x", sample: "https://a/1", localRuleId: "local.a" }],
    });
  });

  test("没有代码时按传输语义归类", () => {
    expect(interpretShareReply({ success: false, message: "unknown action: sniff_rule_share" }, parse, false)).toMatchObject({ code: "host_outdated" });
    expect(interpretShareReply({ success: false, message: "port disconnected" }, parse, true)).toMatchObject({ code: "host_unavailable" });
    // 超时说明请求已送达（云端检查可能很慢）：不是「不可达」。
    expect(interpretShareReply({ success: false, message: "timeout" }, parse, true)).toMatchObject({ code: "host_error" });
    expect(interpretShareReply({ success: false }, parse, false)).toMatchObject({ code: "host_error", message: "request failed" });
  });

  test("成功但数据形状不对 → host_error，不把脏数据交给 UI", () => {
    expect(interpretShareReply({ success: true, data: "ok" }, parse, false)).toEqual({ ok: true, data: 1 });
    expect(interpretShareReply({ success: true, data: { bad: true } }, parse, false)).toMatchObject({ ok: false, code: "host_error" });
  });
});

describe("share DTO parsing", () => {
  const dto = {
    id: "abcd1234abcd1234",
    key: "example",
    title: "Example",
    description: "d",
    sites: ["example.com"],
    status: "active",
    displayStatus: "pending",
    listed: false,
    ruleIds: ["community.u1234567.example"],
    publishedRevision: null,
    latest: { revision: 1, status: "pending", submittedAt: "2026-12-01T00:00:00Z", reviewedAt: null, reviewNote: null },
    delistReason: null,
    createdAt: "2026-12-01T00:00:00Z",
    updatedAt: "2026-12-01T00:00:00Z",
  };

  test("列表保留合法条目、丢弃非法条目，signedIn 只认 true", () => {
    const list = parseSharesList({ signedIn: true, shares: [dto, { ...dto, id: 5 }, { ...dto, displayStatus: "weird" }] });
    expect(list?.signedIn).toBe(true);
    expect(list?.shares.map((s) => s.id)).toEqual(["abcd1234abcd1234"]);
    expect(parseSharesList({ signedIn: "yes", shares: [] })?.signedIn).toBe(false);
    expect(parseSharesList({ signedIn: true })).toBeNull();
  });

  test("分享结果带警告；share 非法时整个应答作废", () => {
    const result = parseShareResult({ share: dto, warnings: [{ code: "site_overlap", message: "m", setId: "s" }] });
    expect(result?.warnings).toEqual([{ code: "site_overlap", message: "m", setId: "s" }]);
    expect(parseShareResult({ share: { ...dto, latest: null }, warnings: [] })).toBeNull();
  });

  test("问题条目缺 code 被丢弃，可选字段只保留字符串", () => {
    expect(parseIssues([{ code: "a", message: "m", param: 3, test: "t" }, { message: "no code" }, "x"])).toEqual([
      { code: "a", message: "m", test: "t" },
    ]);
  });
});
