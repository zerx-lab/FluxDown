// 覆盖：desktop.d.ts 里本组每个导出的全部成员（清单由 gen-members.mjs 生成），逐个断言兼容层有同名函数。
import { expect, test } from "nsh/test";
import { namespaces } from "../../../src/gpui/modules";
import { MEMBERS } from "./members.gen";

type Make = (...args: unknown[]) => Record<string, unknown>;
const api = namespaces["gpui-component"] as unknown as Record<string, Make & { new: Make }>;

const PATCH = "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n";

function build(name: string): Record<string, unknown> {
  const make = api[name]!.new;
  const carousel = () => api.CarouselState!.new(3);
  switch (name) {
    case "BarChart":
    case "LineChart":
    case "AreaChart":
    case "PieChart":
    case "RadarChart":
      return make(() => []);
    case "Editor":
      return make(api.EditorState!.new("x"));
    case "EditorState":
      return make("x", "rust");
    case "Diff":
      return make(api.DiffState!.new(PATCH));
    case "DiffState":
      return make(PATCH, "split");
    case "Carousel":
      return make("c", carousel());
    case "CarouselState":
      return make(3);
    case "CarouselContent":
    case "CarouselPrevious":
    case "CarouselNext":
      return make(carousel());
    case "CarouselItem":
    case "CarouselPaginationItem":
      return make("i", 0, carousel());
    case "QuestionnaireInput":
      return make((api.InputState!.new as Make)(), "other");
    default:
      return make("a", "b");
  }
}

test("every declared member of the rich group exists", () => {
  const missing: string[] = [];
  for (const [name, members] of Object.entries(MEMBERS)) {
    const value = build(name);
    // `in` 不经过未知方法的兜底代理。
    for (const member of members) if (!(member in value) || typeof value[member] !== "function") missing.push(`${name}.${member}`);
  }
  expect(missing).toEqual([]);
});
