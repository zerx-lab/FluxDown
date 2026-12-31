import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../bridge";
import { METHOD, TASK_STATUS } from "../../../shared/protocol";
import { type MessageKey, t } from "../../../i18n";
import { explainFailure } from "../failure";
import CASES from "./failure-cases.json";
import { change, openTask } from "./harness";

const NEW_LINK = "https://vendor.example.com/new.bin";

describe("失败归类", () => {
  // 与 Android、iOS 的通知共用；`message` 照引擎写进任务的格式（native/engine/src）。
  // `key` 是显示的词条，`status` 是它的参数；`text` 是原样显示的插件说明，这时 `key` 为 null。
  for (const { message, key, status, text } of CASES) {
    test(`${JSON.stringify(message)} → ${key ?? text}`, () => {
      const { reason, advice } = explainFailure(message);
      // 界面在认不出时还会附上主机的原文，通知只说原因不明。
      if (key === "appFailUnknown") expect(advice).toBe(t("appFailUnknownAdvice"));
      else expect(reason).toBe(key === null ? text : t(key as MessageKey, { status: status ?? "" }));
    });
  }
});

describe("失败的任务", () => {
  test("写明原因，换链接后接着重试", async () => {
    const { app, fake, until } = await openTask("t-failed", (core) =>
      core.respond(METHOD.DAEMON_TASK_CHANGE_URL, () => ({ ok: true })),
    );
    await until("服务器拒绝了请求（403）");
    await app.press("role:button[更换链接]");
    await app.type("id:task-link-input", NEW_LINK);
    await app.press("id:task-link-editor-save");
    await app.waitUntil(() => fake.argsOf(METHOD.DAEMON_TASK_RESUME).length === 1);
    expect(fake.argsOf(METHOD.DAEMON_TASK_CHANGE_URL)).toEqual([{ taskId: "t-failed", url: NEW_LINK }]);
  });

  test("等自动重试时换链接：主机会撤掉那次重试，由界面接着开始", async () => {
    const { app, fake } = await openTask("t-failed", (core) => {
      change(core, "t-failed", { status: TASK_STATUS.preparing });
      core.respond(METHOD.DAEMON_TASK_CHANGE_URL, () => ({ ok: true }));
    });
    await app.press("id:task-link-edit");
    await app.type("id:task-link-input", NEW_LINK);
    await app.press("id:task-link-editor-save");
    await app.waitUntil(() => fake.argsOf(METHOD.DAEMON_TASK_RESUME).length === 1);
  });

  test("换不了时原因留在编辑区，输入不丢，也不重试", async () => {
    const { app, fake, until } = await openTask("t-failed", (core) =>
      core.respond(METHOD.DAEMON_TASK_CHANGE_URL, () => {
        throw new BridgeError("invalidArgument", "protocol-mismatch");
      }),
    );
    await app.press("role:button[更换链接]");
    await app.type("id:task-link-input", "ftp://vendor.example.com/new.bin");
    await app.press("id:task-link-editor-save");
    await until("协议");
    expect(app.value("id:task-link-input")).toBe("ftp://vendor.example.com/new.bin");
    expect(fake.argsOf(METHOD.DAEMON_TASK_RESUME)).toEqual([]);
  });

  test("经插件解析的任务，换链接时仍能打开来源页", async () => {
    const pageUrl = "https://vendor.example.com/firmware";
    const { app } = await openTask("t-failed", (core) => change(core, "t-failed", { originUrl: "https://vendor.example.com/get?id=32" }), {
      edit: { browserSource: { pageUrl } },
    });
    await app.press("role:button[更换链接]");
    await app.waitFor("id:task-link-page");
  });

  test("主机附加的标签不给人看", async () => {
    const { until, says } = await openTask("t-failed", (core) =>
      change(core, "t-failed", { errorMessage: "unsupported playlist [net:stalled]" }),
    );
    await until("update-3.2.bin");
    expect(says("[net:")).toBe(false);
  });

  test("不能换链接的任务没有「更换链接」", async () => {
    const { app, until } = await openTask("t-failed", (core) =>
      change(core, "t-failed", { url: "magnet:?xt=urn:btih:00", errorMessage: "tracker gave up" }),
    );
    await until("tracker gave up");
    expect(app.shows("role:button[更换链接]")).toBe(false);
  });

  test("插件的请求失败：写归类后的原因，原文能一键复制", async () => {
    const raw =
      "[插件] fluxdown@youtube-down: 插件运行时错误: Error: 插件运行时错误: fetch 失败: error sending request (https://www.youtube.com): client error (Connect): dns error: blocked: host resolves only to non-routable addresses";
    const { app, fake, says, until } = await openTask("t-failed", (core) => change(core, "t-failed", { errorMessage: raw }));
    await until("找不到服务器的地址");
    expect(says("non-routable")).toBe(false);
    await app.press("role:button[复制错误信息]");
    await app.waitUntil(() => fake.argsOf("clipboard.write").length === 1);
    expect(fake.argsOf("clipboard.write")).toEqual([{ text: raw }]);
  });

  test("商店版不显示主机的原文与 P2P 链接，只能复制", async () => {
    const raw = "BT add torrent failed: bad info dictionary";
    const { app, fake, says, until } = await openTask(
      "t-failed",
      (core) => change(core, "t-failed", { errorMessage: raw, fileName: "", url: "magnet:?xt=urn:btih:00" }),
      { params: { flavor: "store" } },
    );
    await until("下载中断，原因不明");
    expect([says("torrent"), says("magnet")]).toEqual([false, false]);
    await app.press("role:button[复制错误信息]");
    await app.waitUntil(() => fake.argsOf("clipboard.write").length === 1);
    expect(fake.argsOf("clipboard.write")).toEqual([{ text: raw }]);
  });
});
