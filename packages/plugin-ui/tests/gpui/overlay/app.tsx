// 测试用应用：按 `host.params.view` 选一个脚本视图。
import { host } from "nsh";
import { boot } from "../../../gpui";
import { namespaces } from "../../../src/gpui/modules";
import { VIEWS } from "./views";

const params = host.params as { view?: string }; // 测试宿主传入的参数就是这个形状
boot({}, VIEWS[params.view ?? "disclosure"]!(namespaces));
