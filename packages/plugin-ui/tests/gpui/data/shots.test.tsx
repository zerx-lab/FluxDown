import { test } from "nsh/test";
import { scenario } from "./open";

for (const [name, dark] of [["light", false], ["dark", true]] as const) {
  test(`data group gallery screenshot (${name})`, async () => {
    const app = await scenario("gallery", dark, 900);
    await app.waitFor("text:当前项目成员");
    await app.wait(300);
    // 出图要 `--target web --headless`;无头引擎只核对能画出来。
    await app.screenshot(`/tmp/plugin-ui-shots/gpui-data-${name}.png`).catch((error: Error) => {
      if (!error.message.includes("needs a real platform")) throw error;
    });
  });
}
