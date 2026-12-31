// 来源：fluxDown（插件页面脚本的索引校验、桥调用校验与限流、批准记录与桥存储）。只转发具名导出，不写逻辑；app 侧代码不得绕过本目录直接导入 fluxDown。

export { createBridge } from "../../../fluxDown/background/page-scripts/bridge";
export type { BridgeDeps } from "../../../fluxDown/background/page-scripts/bridge";
export { fingerprintOf } from "../../../fluxDown/background/page-scripts/ids";
export { parsePageScriptSource, parsePageScriptsIndex } from "../../../fluxDown/background/page-scripts/model";
export type { PageScriptIndexEntry, PageScriptsIndex } from "../../../fluxDown/background/page-scripts/model";
export { createPageScriptStore } from "../../../fluxDown/background/page-scripts/store";
export { MAX_MESSAGE_BYTES } from "../../../fluxDown/background/page-scripts/wire";
export type { BridgeResponse } from "../../../fluxDown/background/page-scripts/wire";
