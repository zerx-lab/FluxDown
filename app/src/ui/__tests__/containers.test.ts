import { expect, open, test } from "nsh/test";

test("折叠区：窄屏大字号下，长标题与概况换行，不挤出箭头", async () => {
  const app = await open("./fixtures/containers.tsx", { width: 320, height: 640, fontScale: 1.6 });
  const button = app.layout("id:advanced")!;
  const inside = button.x + button.width;
  expect(inside).toBe(304);
  for (const text of ["Erweiterte Verbindungseinstellungen für einzelne Server", "Zwei Einstellungen weichen vom Standard ab"]) {
    const { x, width } = app.layout(`text:${text}`)!;
    // 箭头 20，与文字的间距 12。
    expect(x + width).toBeLessThanOrEqual(inside - 32);
  }
});
