// 亮、暗两张截图：`nsh test --target web --headless tests/gpui/overlay/shots.test.tsx`。
import { open, test } from "nsh/test";

for (const dark of [false, true])
  test(`overlay gallery ${dark ? "dark" : "light"}`, async () => {
    const app = await open("./app.tsx", {
      width: 720,
      height: 900,
      platform: "macos",
      host: {
        params: { mode: "gpui", identity: "t@t", view: "gallery", taskId: null, locale: "en", theme: { revision: 1, dark, tokens: {} }, closable: false, routes: [], privileged: false },
      },
    });
    await app.waitFor("text:Stays inside the view near the edge.");
    // 无头运行画不出像素，只核对图库能挂载。
    await app.screenshot(`/tmp/plugin-ui-shots/gpui-overlay-${dark ? "dark" : "light"}.png`).catch((error: unknown) => {
      if (!String(error).includes("needs a real platform")) throw error;
    });
  });
