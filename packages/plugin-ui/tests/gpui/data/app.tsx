// data 组测试应用：按 `host.params.view` 选一个脚本视图，经公开入口 `boot` 挂载。
import { host } from "nsh";
import { boot } from "../../../gpui";
import members from "./members.json";
import { namespaces } from "../../../src/gpui/modules";
import { SCENARIOS } from "./scenarios";

// 测试自己传入的参数,形状由 `open.ts` 决定。
const params = host.params as { view?: string };
const name = params.view ?? "";
boot({}, SCENARIOS[name]!(namespaces, members));
