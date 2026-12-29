// 没有域登记查链接时（商店版），新建下载直接建任务，不发预解析。
import { describe, expect, test } from "nsh/test";
import { METHOD } from "../../../shared/protocol";
import { LINK, openWith, sheetGone } from "./harness";

describe("没有登记文件清单", () => {
  test("单个链接直接建任务", async () => {
    const opened = await openWith(LINK);
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    expect(opened.fake.argsOf(METHOD.DAEMON_GROUP_RESOLVE_PREVIEW)).toEqual([]);
    expect(opened.made()).toBe(1);
  });
});
