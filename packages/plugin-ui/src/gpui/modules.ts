// 模块名 → 命名空间。新的组件家族在这里加一行 import。
import "./components/core";
import "./components/shell";
import "./components/lists";
import "./components/path";
import "./components/button";
import "./components/input";
import "./components/feedback";
import "./components/forms";
import "./components/display";
import "./components/overlay";
import "./components/data";
import "./components/rich";
import { modules } from "./components/registry";
import { fsExports, netExports, osExports, processExports } from "./std";

export const namespaces: Record<string, Record<string, unknown>> = {
  "gpui-kit": modules["gpui-kit"],
  gpui: modules["gpui-kit"],
  "gpui-base": modules["gpui-base"],
  "gpui-component": modules["gpui-component"],
  // 只有类型声明。
  "gpui-shell": modules["gpui-shell"],
  "gpui-fps": modules["gpui-fps"],
  fluxdown: modules.fluxdown,
  process: processExports,
  net: netExports,
  "fs/promises": fsExports,
  os: osExports,
};
