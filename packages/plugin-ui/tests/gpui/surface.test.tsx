import { expect, open, test } from "nsh/test";
import support from "../../src/gpui/support.json";
import surface from "../../src/gpui/surface.gen.json";

test("every declared runtime export and member is reachable", async () => {
  const app = await open("./app.tsx", {
    width: 720,
    height: 900,
    host: {
      params: {
        mode: "gpui",
        identity: "t@t",
        view: "surface",
        taskId: null,
        locale: "zh-CN",
        theme: { revision: 1, dark: false, tokens: {} },
        closable: false,
        routes: [],
        privileged: false,
      },
      handlers: {},
    },
  });
  await app.waitFor("text:surface:done");
  const missing = app
    .texts()
    .filter((text) => text.startsWith("missing:"))
    .map((text) => text.slice("missing:".length));
  expect(missing).toEqual([]);

  const registered = support as Record<string, unknown>;
  const unregistered = Object.entries(surface).flatMap(([module, entries]) =>
    Object.entries(entries as Record<string, { kind: string }>)
      .filter(([name, entry]) => entry.kind !== "type" && !(`${module}.${name}` in registered))
      .map(([name]) => `${module}.${name}`),
  );
  expect(unregistered).toEqual([]);
});
