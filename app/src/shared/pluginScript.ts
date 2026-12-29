// 来源：web/src（插件脚本链接：词法扫描、包内路径解析、错误文字）。只转发具名导出，不写逻辑；app 侧代码不得绕过本目录直接导入 web/src。

export {
  tokenize, literal, locateModule, moduleURLOf, unsupportedModule, missingModule, cyclicModule,
} from "../../../web/src/pages/plugins/nsh/scan";
export type { Token } from "../../../web/src/pages/plugins/nsh/scan";
