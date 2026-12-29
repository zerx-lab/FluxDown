// 亮暗截图：`nsh test --target web --headless tests/gpui/display/shots.test.tsx`。
import { open, test } from "nsh/test";

for (const dark of [false, true])
  test(`display gallery ${dark ? "dark" : "light"}`, async () => {
    const app = await open("./app.tsx", {
      width: 920,
      height: 1500,
      platform: "macos",
      host: {
        params: { mode: "gpui", identity: "t@t", view: "gallery", taskId: null, locale: "zh-CN", theme: { revision: 1, dark, tokens: {} }, closable: false, routes: [], privileged: false },
      },
    });
    await app.waitFor("text:Show notification");
    // 无头运行不绘制画面，只在带 `--target` 时出图。
    await app.screenshot(`/tmp/plugin-ui-shots/gpui-display-${dark ? "dark" : "light"}.png`).catch((error: unknown) => {
      if (!String(error).includes("needs a real platform")) throw error;
    });
  });
