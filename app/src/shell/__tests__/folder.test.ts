import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../bridge/error";
import { createFakeHost, type FakeHost } from "../../bridge/fake/host";
import type { DirectoryListing } from "../../bridge/types";
import { type FsListParams, type FsListResponse, METHOD } from "../../shared/protocol";
import { folderSheetAt, openFixture, type Shell } from "./harness";

const PHONE = "/storage/emulated/0";
const MOVIES = `${PHONE}/Movies`;

function openRow(currentId?: string, before?: (fake: FakeHost) => void): Promise<Shell> {
  const fake = createFakeHost({ currentId });
  before?.(fake);
  return openFixture(fake, "./fixtures/folder.tsx");
}

describe("此手机", () => {
  const NO_ACCESS = "需要「所有文件访问」权限";

  /** 没有「所有文件访问」时外壳不列共享存储；`access` 中途可以改。 */
  const guarded = (access: { granted: boolean }) => (fake: FakeHost) => {
    const list = fake.handlers["files.listDirectories"]!;
    fake.handlers["files.listDirectories"] = async (args) => {
      const found = (await list(args)) as DirectoryListing;
      return access.granted ? found : { ...found, entries: [], access: "needsAccess" };
    };
  };

  test("从「存储位置」走到目录并选定，下次从那里开始；清除后回到跟随的设置", async () => {
    const { app, fake, says, until } = await openRow();
    expect(app.shows("跟随全局")).toBe(true);
    await app.press("id:folder");
    expect(says("存储位置")).toBe(true);
    expect(app.enabled("id:folder-choose")).toBe(false);
    await app.press("text:内部存储");
    await app.press("text:Movies");
    expect(app.shows("内部存储 › Movies")).toBe(true);
    await app.press("id:folder-choose");
    await until(`目录 [${MOVIES}]`);

    await app.press("id:folder");
    expect(says("没有子目录")).toBe(true);
    await app.press("id:folder-parent");
    await app.press("id:folder-parent");
    // 存储的根目录之上是「存储位置」，再往上没有了。
    expect([app.shows("id:place-download"), app.shows("id:folder-parent")]).toEqual([true, false]);
    await app.back();
    await app.press("id:folder-clear");
    await until("目录 []");
    expect(fake.argsOf("files.pickDirectory")).toEqual([]);
  });

  test("没有权限：就地授权，回来就列出内容，可以选「Download」本身", async () => {
    const access = { granted: false };
    const { app, says, until } = await openRow(undefined, (host) => {
      guarded(access)(host);
      host.handlers["permission.request"] = () => {
        access.granted = true;
        return Promise.resolve({ state: "granted" });
      };
    });
    await app.press("id:folder");
    await app.press("id:place-download");
    expect(says(NO_ACCESS)).toBe(true);
    expect([app.enabled("id:folder-choose"), app.shows("id:folder-new")]).toEqual([false, false]);
    await app.press("role:button[去授权]");
    expect([says(NO_ACCESS), app.shows("text:FluxDown")]).toEqual([false, true]);
    await app.press("id:folder-choose");
    await until(`目录 [${PHONE}/Download]`);
  });

  test("没有授权就回来：仍说明原因；自己去系统设置里开了，回到应用就列出；返回一次关上面板，目录不变", async () => {
    const access = { granted: false };
    const { app, fake, says, until } = await openRow(undefined, guarded(access));
    await app.press("id:folder");
    await app.press("id:place-download");
    await app.press("role:button[去授权]");
    expect(fake.argsOf("permission.request")).toEqual([{ name: "allFiles" }]);
    expect(says(NO_ACCESS)).toBe(true);

    fake.emit("lifecycle", { visible: false });
    access.granted = true;
    fake.emit("lifecycle", { visible: true });
    await app.waitFor("text:FluxDown");
    await app.back();
    await app.waitFor("id:folder-sheet", { state: "gone" });
    await until("目录 []");
  });

  test("系统保护的目录：说明不能存到这里，不能选，可以退回", async () => {
    const { app, says } = await openRow(undefined, (host) => {
      const list = host.handlers["files.listDirectories"]!;
      host.handlers["files.listDirectories"] = async (args) => {
        const found = (await list(args)) as DirectoryListing;
        return found.path === MOVIES ? { ...found, access: "protected" } : found;
      };
    });
    await app.press("id:folder");
    await app.press("text:内部存储");
    await app.press("text:Movies");
    expect(says("Android 保护此文件夹")).toBe(true);
    expect([app.enabled("id:folder-choose"), app.shows("id:folder-new")]).toEqual([false, false]);
    await app.press("id:folder-parent");
    expect(app.enabled("id:folder-choose")).toBe(true);
  });

  test("应用目录的上级是「存储位置」，不走进系统保护的目录；选了它，下次仍从「存储位置」开始", async () => {
    const { app, says, until } = await openRow();
    await app.press("id:folder");
    await app.press("id:place-app");
    expect(app.shows("应用目录 › Download")).toBe(true);
    await app.press("id:folder-choose");
    await until(`目录 [${PHONE}/Android/data/com.fluxdown.app/files/Download]`);

    await app.press("id:folder");
    await app.press("id:place-app");
    await app.press("id:folder-parent");
    await app.press("id:folder-parent");
    expect(app.shows("id:place-download")).toBe(true);
    expect(says("com.fluxdown.app › ")).toBe(false);
  });

  test("新建文件夹：失败时写明原因，建好就进去；返回只退回列表", async () => {
    const { app, fake, says, until } = await openRow();
    await app.press("id:folder");
    await app.press("id:place-download");
    await app.press("id:folder-new");
    expect(app.enabled("id:folder-create")).toBe(false);
    await app.back();
    expect([app.shows("id:folder-name"), app.shows("text:FluxDown")]).toEqual([false, true]);

    await app.press("id:folder-new");
    await app.type("id:folder-name", "电影");
    fake.fail("files.createDirectory", new BridgeError("ioError", "read-only", undefined, "无法创建「电影」。"), 1);
    await app.press("id:folder-create");
    expect(says("无法创建「电影」。")).toBe(true);
    await app.press("id:folder-create");
    expect(app.shows("内部存储 › Download › 电影")).toBe(true);
    await app.press("id:folder-choose");
    await until(`目录 [${PHONE}/Download/电影]`);
  });

  test("打不开的存储：说明原因，可以重试，也可以回到「存储位置」", async () => {
    const { app, fake, says } = await openRow();
    fake.fail("files.listDirectories", new BridgeError("unavailable", "not mounted", undefined, "存储不可用。"), 2);
    await app.press("id:folder");
    await app.press("text:内部存储");
    expect(says("存储不可用。")).toBe(true);
    await app.press("role:button[存储位置]");
    expect([says("存储不可用。"), app.shows("id:place-download")]).toEqual([false, true]);
    await app.press("text:内部存储");
    await app.press("role:button[重试]");
    expect([says("存储不可用。"), app.shows("text:Movies")]).toEqual([false, true]);
  });

  test("选定后不能写入：写明原因，目录不变", async () => {
    const { app, until } = await openRow(undefined, (host) => {
      host.handlers["files.checkDirectory"] = () =>
        Promise.resolve({ writable: false, needsAccess: false, removable: true, freeBytes: null });
    });
    await app.press("id:folder");
    await app.press("id:place-download");
    await app.press("id:folder-choose");
    await until("无法保存到这个文件夹");
    expect(app.shows("跟随全局")).toBe(true);
  });

  test("iPhone 用系统选择器：取消不算出错，选好就采用", async () => {
    const fake = createFakeHost({ params: { platform: "ios", apiLevel: null } });
    fake.fail("files.pickDirectory", new BridgeError("cancelled", "picker dismissed"), 1);
    const { app, says } = await openFixture(fake, "./fixtures/folder.tsx", { platform: "ios" });
    await app.press("id:folder");
    await app.waitUntil(() => fake.argsOf("files.pickDirectory").length === 1 && app.enabled("id:folder"));
    expect([says("目录 []"), app.shows("id:folder-sheet")]).toEqual([true, false]);
    await app.press("id:folder");
    await app.waitUntil(() => says("/Documents]"));
    expect(app.shows("id:folder-sheet")).toBe(false);
  });

  test("选定时权限没有了：拒绝时写明原因，授权后采用刚选的目录", async () => {
    let granted = false;
    const { app, fake, says, until } = await openRow(undefined, (host) => {
      folderSheetAt(MOVIES)(host);
      host.handlers["files.checkDirectory"] = () =>
        Promise.resolve({ writable: granted, needsAccess: !granted, removable: false, freeBytes: null });
      host.handlers["permission.request"] = () => {
        granted = true;
        return Promise.resolve({ state: "granted" });
      };
    });
    const choose = async () => {
      await app.press("id:folder");
      await app.press("id:place-download");
      await app.press("id:folder-choose");
    };
    app.onDialog(() => "取消");
    await choose();
    await until("没有写入这个文件夹的权限");
    expect(fake.argsOf("permission.request")).toEqual([]);

    app.onDialog(() => "去授权");
    await choose();
    await until(`目录 [${MOVIES}]`);
    expect(says("没有写入这个文件夹的权限")).toBe(false);
  });

  test("确认途中换了主机，手机的路径不会写给它", async () => {
    const { app, fake, says } = await openRow();
    await app.press("改用 Movies 并改投 NAS");
    expect(fake.argsOf("files.checkDirectory")).toEqual([{ path: MOVIES }]);
    expect(says("目录 []")).toBe(true);
  });
});

describe("其他主机", () => {
  const ROOT = "/volume1/downloads";
  const TREE: Record<string, string[]> = { "/volume1": ["downloads"], [ROOT]: ["剧集", "电影"], [`${ROOT}/电影`]: [] };
  const list = ({ path = ROOT }: FsListParams): FsListResponse => {
    const names = TREE[path];
    if (names === undefined) throw new BridgeError("notFound", `${path} not found`);
    return {
      path,
      parent: path === "/volume1" ? null : path.slice(0, path.lastIndexOf("/")),
      dirs: names.map((name) => ({ name, path: `${path}/${name}` })),
      denied: false,
    };
  };
  const nas = (fake: FakeHost) => {
    fake.core("nas").respond(METHOD.DAEMON_FS_LIST, (params) => list((params ?? {}) as FsListParams));
  };

  test("从默认目录开始逐级浏览，选定当前这一级", async () => {
    const { app, fake, until } = await openRow("nas", nas);
    await app.press("id:folder");
    await until(`书房 NAS · ${ROOT}`);
    await app.press("text:电影");
    await until("没有子目录");
    await app.press("id:folder-parent");
    await app.waitFor("text:剧集");
    await app.press("id:folder-parent");
    await app.waitFor("text:downloads");
    // 最上一级没有「上级目录」。
    expect(app.shows("id:folder-parent")).toBe(false);
    await app.press("id:folder-choose");
    await until("目录 [/volume1]");
    expect(fake.argsOf("files.pickDirectory")).toEqual([]);
  });

  test("原来的目录打不开时说明原因，可以改从默认目录开始", async () => {
    const { app, says, until } = await openRow("nas", nas);
    await app.press("id:folder");
    await app.waitFor("text:电影");
    await app.press("text:剧集");
    await until(`${ROOT}/剧集`);
    // 没有列出内容的目录不能选，仍停在上一级。
    expect(app.shows("text:电影")).toBe(true);
    await app.press("默认保存目录");
    await app.waitUntil(() => !says(`${ROOT}/剧集`));
    await app.press("id:folder-choose");
    await until(`目录 [${ROOT}]`);
  });

  test("浏览途中换了主机，面板关闭且不写入", async () => {
    const { app, fake, until } = await openRow("nas", nas);
    await app.press("id:folder");
    await app.waitFor("text:电影");
    fake.emit("open", { target: "downloads", hostId: "local" });
    await app.waitFor("id:folder-sheet", { state: "gone" });
    await until("目录 []");
  });
});
