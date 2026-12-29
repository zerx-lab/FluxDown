// 测试用应用：按 `host.params.view` 选一个脚本视图，经公开入口 `boot` 挂载。
import { host } from "nsh";
import { boot } from "../../gpui";
import { namespaces } from "../../src/gpui/modules";
import surface from "../../src/gpui/surface.gen.json";
import { SCENARIOS } from "./scenarios";
import { surfaceView } from "./surface";

const name = (host.params as { view?: string }).view ?? "";
boot({}, name === "surface" ? surfaceView(namespaces, surface, namespaces) : SCENARIOS[name]!(namespaces));
