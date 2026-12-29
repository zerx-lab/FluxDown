// 覆盖：desktop.d.ts 里本组每个导出的全部成员（清单由 gen-members.ts 生成），逐个断言兼容层有同名函数。
import { expect, test } from "nsh/test";
import { namespaces } from "../../../src/gpui/modules";
import { MEMBERS } from "./members.gen";

type Api = Record<string, { new: (...args: unknown[]) => unknown }>;

const noop = () => null;
const rows = () => [];

function build(module: "gpui-base" | "gpui-component", name: string): unknown {
  const api = namespaces[module] as Api;
  const make = api[name]!.new;
  const div = (namespaces["gpui-kit"] as { div: () => unknown }).div;
  const args: Record<string, () => unknown[]> = {
    Tooltip: () => ["id", "label", "text"],
    Menu: () => ["File"],
    MenuItem: () => ["Save", "doc.save"],
    MenuBar: () => ["Bar"],
    NativeMenuItem: () => ["Save", "doc.save"],
    NativeMenuTrigger: () => ["id", "label"],
    DropdownMenu: () => ["id", "label"],
    DropdownButton: () => ["id", "label"],
    Command: () => [(api.CommandState as unknown as () => unknown)()],
    CommandItem: () => ["Open"],
    CommandGroup: () => ["Group"],
    Dialog: () => ["id", "label", noop],
    AlertDialog: () => ["id", "label", noop],
    Sheet: () => ["id", "label", noop],
    SidebarMenuItem: () => ["Projects"],
    AccordionHeader: () => [div()],
    Popup: () => ["id", div()],
  };
  if (module === "gpui-component") {
    args.Popover = () => ["id", "label"];
    args.Combobox = () => ["id", rows, noop, noop];
    args.Select = () => ["id", rows, noop, noop];
    args.List = () => ["id", rows, noop];
  }
  if (name === "CommandState") return make();
  return make(...(args[name]?.() ?? ["id"]));
}

for (const module of ["gpui-component", "gpui-base"] as const) {
  test(`${module}: every declared member of the overlay group exists`, () => {
    const missing: string[] = [];
    for (const [name, members] of Object.entries(MEMBERS[module])) {
      if (name === "pagination_items") {
        if (typeof (namespaces[module] as Record<string, unknown>)[name] !== "function") missing.push(name);
        continue;
      }
      // `in` 不经过未知方法的兜底代理。
      const value = build(module, name) as Record<string, unknown>;
      for (const member of members)
        if (!(member in value) || typeof value[member] !== "function") missing.push(`${name}.${member}`);
    }
    expect(missing).toEqual([]);
  });
}

test("argument errors surface at the call site", () => {
  const c = namespaces["gpui-component"] as Api;
  const base = namespaces["gpui-base"] as { pagination_items: (current: number, total: number, visible?: number) => unknown };
  expect(() => c.Dialog!.new("id", "label", "not a function")).toThrow("two non-empty strings and a callback");
  expect(() => c.MenuItem!.new("", "a")).toThrow("non-empty");
  expect(() => (c.TabBar!.new("t") as { child: (v: unknown) => unknown }).child(c.StepperItem!.new())).toThrow("accepts only registered Tab children");
  expect(() => (c.Pagination!.new("p") as { current_page: (n: number) => unknown }).current_page(0)).toThrow("positive integer");
  expect(base.pagination_items(10, 20, 7)).toEqual([
    { page: 1 },
    { ellipsis: [2, 7] },
    { page: 8 },
    { page: 9 },
    { page: 10 },
    { page: 11 },
    { page: 12 },
    { ellipsis: [13, 19] },
    { page: 20 },
  ]);
});
