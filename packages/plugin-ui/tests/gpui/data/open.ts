// data 组测试共用的宿主参数。
import { open } from "nsh/test";

export const scenario = (view: string, dark = false, height = 700) =>
  open("./app.tsx", {
    width: 800,
    height,
    host: {
      // 脚本视图不调宿主;web 目标也不支持 `handlers`。
      params: { mode: "gpui", identity: "t@t", view, taskId: null, locale: "zh-CN", theme: { revision: 1, dark, tokens: {} }, closable: false, routes: [], privileged: false },
    },
  });
