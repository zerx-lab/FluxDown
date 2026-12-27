import { describe, expect, test } from "nsh/test";
import { BridgeError, type CaptureRequest, sampleCapture } from "../../../bridge";
import { METHOD } from "../../../shared/protocol";
import { linked } from "../../pairing/__tests__/harness";
import { overflowing } from "../../task/__tests__/harness";
import { LINK, type Opened, type OpenOptions, openNewTask, openSheet, settle } from "./harness";

const CHINESE = { prefs: {}, add: "新建下载" };
/** 界面语言只看偏好，不看 `params.locale`。 */
const GERMAN = { prefs: { "mobile.locale": "de" }, add: "Neuer Download" };
const SCREENS = [
  { name: "小屏", width: 320, height: 568, fontScale: 1, keyboard: 253, language: CHINESE },
  { name: "小屏大字号", width: 320, height: 640, fontScale: 1.6, keyboard: 253, language: CHINESE },
  { name: "手机大字号德文", width: 390, height: 844, fontScale: 1.6, keyboard: 336, language: GERMAN },
  { name: "平板德文", width: 840, height: 900, fontScale: 1, keyboard: 320, language: GERMAN },
];
const NAME = "a-very-long-unbroken-file-name-".repeat(6);
const SIGNED = `https://cdn.example/${NAME}.mkv?X-Amz-Signature=${"0123456789abcdef".repeat(12)}`;

for (const { name, width, height, fontScale, keyboard, language } of SCREENS) {
  describe(`${name}：${width} × ${height}，字号 ${fontScale}`, () => {
    const open = (options?: Pick<OpenOptions, "probe" | "before">) =>
      openNewTask({ params: { prefs: language.prefs }, open: { width, height, fontScale }, ...options });
    const openPanel = (opened: Opened) => openSheet(opened, language.add);

    test("一个长文件名的链接，展开全部选项", async () => {
      const opened = await open({ probe: () => ({ fileName: `${NAME}.mkv`, totalBytes: 4_600_000_000 }) });
      const { app } = opened;
      await openPanel(opened);
      expect(overflowing(opened, width)).toEqual([]);
      await app.paste("id:new-input", { text: SIGNED });
      await settle(opened);
      expect(overflowing(opened, width)).toEqual([]);
      await app.press("id:new-options");
      await app.waitFor("id:new-threads");
      await settle(opened);
      expect(overflowing(opened, width)).toEqual([]);
    });

    test("键盘弹出时主按钮整个露在键盘上方", async () => {
      const opened = await open();
      await openPanel(opened);
      await opened.app.setKeyboardHeight(keyboard);
      await opened.app.paste("id:new-input", { text: LINK });
      await settle(opened);
      const button = opened.app.layout("id:new-start-button")!;
      expect(button.y + button.height).toBeLessThanOrEqual(height - keyboard);
    });

    test("多个链接、认不出的行与没有添加成功的结果", async () => {
      const opened = await open();
      const { app } = opened;
      await openPanel(opened);
      await app.paste("id:new-input", { text: `${SIGNED}\n${LINK}\nsftp://host/file\nnot a link` });
      await settle(opened);
      expect(overflowing(opened, width)).toEqual([]);
      opened.fake.fail(METHOD.DAEMON_TASK_CREATE_MANY, new BridgeError("conflict", "busy"), Number.POSITIVE_INFINITY);
      await app.press("id:new-start-button");
      await app.waitFor("id:batch-return");
      expect(overflowing(opened, width)).toEqual([]);
    });

    test("由当前主机代发的设备，两边的名称都很长", async () => {
      const opened = await open({
        before(fake) {
          void fake.handlers["hosts.update"]({ id: "nas", name: NAME });
          void fake.handlers["hosts.setCurrent"]({ id: "nas" });
          const core = fake.core("nas");
          core.replace({ ...core.snapshot, linkedDevices: [linked({ fingerprint: "0ff1ce01", name: NAME })] });
        },
      });
      const { app } = opened;
      await openPanel(opened);
      await app.press("id:new-destination");
      await app.waitFor("id:destination-link:0ff1ce01");
      await app.press("id:destination-link:0ff1ce01");
      expect(overflowing(opened, width)).toEqual([]);
      await app.back();
      await app.waitFor("id:destination-sheet", { state: "gone" });
      expect(app.accessibility("id:new-destination")?.description).toContain(NAME);
      expect(overflowing(opened, width)).toEqual([]);
    });

    test("外部唤起的说明", async () => {
      const opened = await open();
      const request: Partial<CaptureRequest> = {
        links: [{ url: SIGNED, fileName: `${NAME}.mkv`, size: null }],
        cookies: "sid=1",
        saveDir: `/storage/${NAME}`,
        saveDirState: "unwritable",
      };
      await opened.app.host.send("capture", sampleCapture({ id: "c1", ...request }));
      await opened.app.waitFor("id:new-input");
      await settle(opened);
      expect(overflowing(opened, width)).toEqual([]);
    });
  });
}
