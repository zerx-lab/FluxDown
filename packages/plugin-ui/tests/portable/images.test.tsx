// `flux-image:` 图片：经宿主取回、按 id 缓存、失败按 2s 指数退避最多重试 3 次。
import { expect, test } from "nsh/test";
import type { App } from "nsh/test";
import { column, frame, IMAGE_ID, node, openPortable, PNG_1X1 } from "./harness";

const picture = (id: string, alt: string) => node(id, "image", { src: `flux-image:${IMAGE_ID}`, alt });
const requests = (app: App) => app.host!.calls().filter((call) => call.name === "portable.image");

test("同一图片只取一次，跨帧复用", async () => {
  const tree = column([picture("a", "图甲"), picture("b", "图乙")]);
  const app = await openPortable(tree);
  expect(requests(app)).toEqual([{ name: "portable.image", data: { id: IMAGE_ID } }]);
  expect(app.shows("text:图甲")).toBeFalsy();
  expect(app.count("label:图甲")).toBe(1);
  expect(app.count("label:图乙")).toBe(1);
  await frame(app, 2, tree);
  expect(requests(app)).toHaveLength(1);
});

test("失败后按 2s、4s、8s 重试，之后放弃并显示替代文字", async () => {
  const app = await openPortable(column([picture("a", "图甲")]), {
    open: { clock: {} },
    handlers: {
      "portable.image": () => {
        throw new Error("404");
      },
    },
  });
  expect(requests(app)).toHaveLength(1);
  for (const [delay, total] of [
    [2000, 2],
    [4000, 3],
    [8000, 4],
  ] as const) {
    await app.clock!.runFor(delay - 1);
    expect(requests(app)).toHaveLength(total - 1);
    await app.clock!.runFor(1);
    expect(requests(app)).toHaveLength(total);
  }
  await app.clock!.runFor(60_000);
  expect(requests(app)).toHaveLength(4);
  expect(app.shows("text:图甲")).toBeTruthy();
});

test("重试成功后显示图片；图片离开树后停止重试", async () => {
  let attempts = 0;
  const app = await openPortable(column([picture("a", "图甲")]), {
    open: { clock: {} },
    handlers: {
      "portable.image": () => {
        attempts += 1;
        if (attempts === 1) throw new Error("暂时失败");
        return PNG_1X1;
      },
    },
  });
  await app.clock!.runFor(2000);
  expect(app.shows("text:图甲")).toBeFalsy();

  const failing = await openPortable(column([picture("a", "图甲")]), {
    open: { clock: {} },
    handlers: {
      "portable.image": () => {
        throw new Error("404");
      },
    },
  });
  await frame(failing, 2, column([]));
  await failing.clock!.runFor(60_000);
  expect(requests(failing)).toHaveLength(1);
});

test("远程地址不请求也不加载，只显示替代文字", async () => {
  const app = await openPortable(column([node("a", "image", { src: "https://example.com/x.png", alt: "远程图" })]));
  expect(app.shows("text:远程图")).toBeTruthy();
  expect(requests(app)).toEqual([]);
});
