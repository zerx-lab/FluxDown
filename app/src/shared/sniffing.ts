// 来源：fluxDown（浏览器扩展的资源可信度与分类规则）。只转发具名导出，不写逻辑；app 侧代码不得绕过本目录直接导入 fluxDown。
export { computeConfidence } from "../../../fluxDown/background/resource-policy";
export { compileBundled } from "../../../fluxDown/rules/engine";
export type { ResourceType } from "../../../fluxDown/utils/resource-types";
