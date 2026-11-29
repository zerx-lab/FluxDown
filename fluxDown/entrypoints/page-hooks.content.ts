/**
 * MAIN world 钩子入口（Chrome / Edge / Firefox 128+）：由浏览器在 document_start 直接注入页面环境，
 * 保证赶在页面脚本之前装好 fetch / XHR / MSE 钩子。
 *
 * 不进 manifest：后台 background/page-hooks-registration.ts 按规则（hooks 规则的 excludeMatches）
 * 动态注册，下面的选项只作 WXT 产物声明，注册参数以该文件为准。
 */
import { defineContentScript } from "wxt/utils/define-content-script";
import { start } from "@/page/hooks";

export default defineContentScript({
  matches: ["<all_urls>"],
  world: "MAIN",
  runAt: "document_start",
  allFrames: true,
  matchAboutBlank: true,
  registration: "runtime",
  main() {
    start();
  },
});
