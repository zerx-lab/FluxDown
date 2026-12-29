// 测试用应用：按 `host.params.view` 选一个脚本视图。视图只用脚本能拿到的模块导出。
import { host } from "nsh";
import { boot } from "../../../gpui";
import { namespaces } from "../../../src/gpui/modules";
import { VIEWS } from "./views";

boot({}, VIEWS[(host.params as { view?: string }).view ?? "controls"]!(namespaces));
