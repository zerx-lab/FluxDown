// 明暗两张整页截图：`nsh test --target web --headless tests/portable/shots/shots.test.tsx`。
// 无头引擎不绘制，普通 `nsh test` 下只核对样例能渲染出来。
import { open, test } from "nsh/test";

for (const [entry, name] of [
  ["./Light.tsx", "light"],
  ["./Dark.tsx", "dark"],
] as const) {
  test(`截图 ${name}`, async () => {
    const app = await open(entry, { width: 720, height: 2100 });
    await app.waitFor("可移植视图样例");
    await app.wait(500);
    await app.screenshot(`/tmp/plugin-ui-shots/portable-${name}.png`).catch((error: unknown) => {
      if (!String(error).includes("needs a real platform")) throw error;
    });
  });
}
