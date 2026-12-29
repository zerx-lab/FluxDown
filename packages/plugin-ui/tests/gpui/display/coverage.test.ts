// 覆盖：desktop.d.ts 里本组每个导出的全部成员（清单由 gen-members.mjs 生成），逐个断言兼容层有同名函数。
import { expect, test } from "nsh/test";
import { namespaces } from "../../../src/gpui/modules";
import { FPS_FUNCTIONS, MEMBERS } from "./members.gen";

type Api = Record<string, { new: (...args: unknown[]) => unknown; markdown: (...args: unknown[]) => unknown }>;

function build(module: "gpui-base" | "gpui-component", name: string): unknown {
  const api = namespaces[module] as Api;
  if (name === "TextView") return api[name]!.markdown("id", "text");
  const make = api[name]!.new;
  if (name === "MessageScroller") return make("id", api.MessageScrollerState!.new(1), () => "row");
  if (name === "MessageScrollerState") return make(1);
  if (name === "Notification") return make("id", "label", () => {});
  if (name === "Breadcrumb") return make(["a"]);
  if (name === "Kbd") return make("cmd-k");
  if (name === "Icon" || name === "Image" || name === "AvatarImage") return make("icons/check.svg");
  if (name === "DescriptionItem" || name === "Text" || name === "ShimmerText") return make("text");
  return make("id", "text");
}

for (const module of ["gpui-component", "gpui-base"] as const) {
  test(`${module}: every declared member of the display group exists`, () => {
    const missing: string[] = [];
    for (const [name, members] of Object.entries(MEMBERS[module])) {
      const value = build(module, name) as Record<string, unknown>;
      // `in` 不经过未知方法的兜底代理。
      for (const member of members)
        if (!(member in value) || typeof value[member] !== "function") missing.push(`${name}.${member}`);
    }
    expect(missing).toEqual([]);
  });
}

test("gpui-fps: every declared function exists", () => {
  expect(FPS_FUNCTIONS.filter((name) => typeof namespaces["gpui-fps"]![name] !== "function")).toEqual([]);
});
