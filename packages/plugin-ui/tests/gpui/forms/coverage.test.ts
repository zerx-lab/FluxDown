// 覆盖：desktop.d.ts 里本组每个导出的全部成员（清单由 gen-members.mjs 生成），逐个断言兼容层有同名函数。
import { expect, test } from "nsh/test";
import { FocusHandle } from "../../../src/gpui/handles";
import { namespaces } from "../../../src/gpui/modules";
import { MEMBERS } from "./members.gen";

type Api = Record<string, { new: (...args: unknown[]) => unknown }>;

function build(module: "gpui-base" | "gpui-component", name: string): unknown {
  const api = namespaces[module] as Api;
  const states: Record<string, () => unknown> = {
    Textarea: () => api.TextareaState!.new(),
    InputGroupTextarea: () => api.TextareaState!.new(),
    Slider: () => api.SliderState!.new(),
    SliderTrack: () => api.SliderState!.new(),
    SliderIndicator: () => api.SliderState!.new(),
    SliderThumb: () => api.SliderState!.new(),
    OtpInput: () => api.OtpState!.new(4),
    NumberInput: () => (namespaces["gpui-base"] as Api).InputState!.new(),
    ColorPicker: () => api.ColorPickerState!.new(),
    Calendar: () => api.CalendarState!.new(),
    DatePicker: () => api.DatePickerState!.new(),
    TimeField: () => api.TimeFieldState!.new(),
  };
  const make = api[name]!.new;
  if (name.endsWith("State")) return name === "OtpState" ? make(4) : make();
  if (module === "gpui-base" && name === "DatePicker") return make("id", new FocusHandle());
  if (states[name]) return make(states[name]!());
  if (["Field", "Form", "VForm", "HForm"].includes(name)) return make();
  return make(name === "Label" ? "text" : "id");
}

for (const module of ["gpui-component", "gpui-base"] as const) {
  test(`${module}: every declared member of the forms group exists`, () => {
    const missing: string[] = [];
    for (const [name, members] of Object.entries(MEMBERS[module])) {
      // `in` 不经过未知方法的兜底代理。
      const value = build(module, name) as Record<string, unknown>;
      for (const member of members)
        if (!(member in value) || typeof value[member] !== "function") missing.push(`${name}.${member}`);
    }
    expect(missing).toEqual([]);
  });
}
