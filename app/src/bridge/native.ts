// CONTRACT §3 全部调用的封装：`native.<域>.<动作>(args)`。
import type { HostPort } from "./call";
import { callHost, DEFAULT_TIMEOUT, NO_TIMEOUT } from "./call";
import { restoreError, toRpcError } from "./error";
import type { HostCallName, HostCalls } from "./types";

type Invoke<K extends HostCallName> = (args: HostCalls[K]["args"]) => Promise<HostCalls[K]["result"]>;

export interface CoreRequest {
  sessionId: string;
  method: string;
  params?: object;
}

export interface Native {
  session: {
    open: Invoke<"session.open">;
    close: Invoke<"session.close">;
    retry: Invoke<"session.retry">;
  };
  core: {
    /** 协议调用；失败以 `RpcError` 拒绝，其余封装以 `BridgeError` 拒绝。 */
    invoke<R>(request: CoreRequest): Promise<R>;
  };
  hostUpdate: {
    open: Invoke<"hostUpdate.open">;
    check: Invoke<"hostUpdate.check">;
    install: Invoke<"hostUpdate.install">;
    cancel: Invoke<"hostUpdate.cancel">;
    close: Invoke<"hostUpdate.close">;
  };
  hosts: {
    list: Invoke<"hosts.list">;
    add: Invoke<"hosts.add">;
    update: Invoke<"hosts.update">;
    remove: Invoke<"hosts.remove">;
    setCurrent: Invoke<"hosts.setCurrent">;
  };
  prefs: { set: Invoke<"prefs.set"> };
  secure: { authenticate: Invoke<"secure.authenticate"> };
  locale: { set: Invoke<"locale.set"> };
  files: {
    open: Invoke<"files.open">;
    openFolder: Invoke<"files.openFolder">;
    share: Invoke<"files.share">;
    canOpen: Invoke<"files.canOpen">;
    pickDirectory: Invoke<"files.pickDirectory">;
    listDirectories: Invoke<"files.listDirectories">;
    createDirectory: Invoke<"files.createDirectory">;
    checkDirectory: Invoke<"files.checkDirectory">;
    storage: Invoke<"files.storage">;
    pickTorrents: Invoke<"files.pickTorrents">;
    submitTorrents: Invoke<"files.submitTorrents">;
    readText: Invoke<"files.readText">;
    exportText: Invoke<"files.exportText">;
  };
  export: {
    pickTree: Invoke<"export.pickTree">;
    clearTree: Invoke<"export.clearTree">;
    retry: Invoke<"export.retry">;
  };
  permission: { status: Invoke<"permission.status">; request: Invoke<"permission.request"> };
  system: {
    openSettings: Invoke<"system.openSettings">;
    openUrl: Invoke<"system.openUrl">;
    leave: Invoke<"system.leave">;
    keepAwake: Invoke<"system.keepAwake">;
    background: Invoke<"system.background">;
  };
  tile: { request: Invoke<"tile.request"> };
  clipboard: { read: Invoke<"clipboard.read">; write: Invoke<"clipboard.write"> };
  app: { ready: Invoke<"app.ready"> };
  capture: { done: Invoke<"capture.done"> };
  notify: { test: Invoke<"notify.test"> };
  update: {
    status: Invoke<"update.status">;
    check: Invoke<"update.check">;
    download: Invoke<"update.download">;
    cancel: Invoke<"update.cancel">;
    install: Invoke<"update.install">;
    setChannel: Invoke<"update.setChannel">;
    skip: Invoke<"update.skip">;
  };
  lan: { browse: { start: Invoke<"lan.browse.start">; stop: Invoke<"lan.browse.stop"> } };
  image: { pickAvatar: Invoke<"image.pickAvatar">; avatarData: Invoke<"image.avatarData"> };
  qr: { encode: Invoke<"qr.encode">; share: Invoke<"qr.share"> };
  /** 只有 Android 外壳有。 */
  browser: {
    available: Invoke<"browser.available">;
    features: Invoke<"browser.features">;
    download: Invoke<"browser.download">;
    links: Invoke<"browser.links">;
    configure: Invoke<"browser.configure">;
    setScripts: Invoke<"browser.setScripts">;
    saveFile: Invoke<"browser.saveFile">;
    discardFile: Invoke<"browser.discardFile">;
    entry: Invoke<"browser.entry">;
    requestDefault: Invoke<"browser.requestDefault">;
    setIcon: Invoke<"browser.setIcon">;
    closeTab: Invoke<"browser.closeTab">;
    clearData: Invoke<"browser.clearData">;
  };
  /** 只有完整版外壳有。 */
  plugins: {
    stage: Invoke<"plugins.stage">;
    staged: Invoke<"plugins.staged">;
    forget: Invoke<"plugins.forget">;
  };
  diagnostics: {
    collect: Invoke<"diagnostics.collect">;
    exportLogs: Invoke<"diagnostics.exportLogs">;
    sharedLogs: Invoke<"diagnostics.sharedLogs">;
    pickSharedLogs: Invoke<"diagnostics.pickSharedLogs">;
  };
  log: { write: Invoke<"log.write"> };
}

export function createNative(port: HostPort): Native {
  const quick =
    <K extends HostCallName>(name: K, timeout: number = DEFAULT_TIMEOUT): Invoke<K> =>
    (args) =>
      callHost(port, name, args, timeout);
  /** 等用户操作（系统选择器、权限弹窗）或时长不可预计（连接、传输）的调用。 */
  const waiting = <K extends HostCallName>(name: K): Invoke<K> => quick(name, NO_TIMEOUT);

  return {
    session: {
      open: waiting("session.open"),
      close: quick("session.close"),
      retry: quick("session.retry"),
    },
    core: {
      async invoke<R>(request: CoreRequest): Promise<R> {
        let text: string;
        try {
          text = await callHost(port, "core.invoke", request, NO_TIMEOUT);
        } catch (error) {
          throw toRpcError(restoreError(error), request.method);
        }
        return JSON.parse(text) as R;
      },
    },
    hostUpdate: {
      open: waiting("hostUpdate.open"),
      check: waiting("hostUpdate.check"),
      install: waiting("hostUpdate.install"),
      cancel: waiting("hostUpdate.cancel"),
      close: quick("hostUpdate.close"),
    },
    hosts: {
      list: quick("hosts.list"),
      add: waiting("hosts.add"),
      update: waiting("hosts.update"),
      remove: quick("hosts.remove"),
      setCurrent: quick("hosts.setCurrent"),
    },
    prefs: { set: quick("prefs.set") },
    secure: { authenticate: waiting("secure.authenticate") },
    locale: { set: quick("locale.set") },
    files: {
      open: quick("files.open"),
      openFolder: quick("files.openFolder"),
      share: waiting("files.share"),
      canOpen: quick("files.canOpen"),
      pickDirectory: waiting("files.pickDirectory"),
      listDirectories: quick("files.listDirectories"),
      createDirectory: quick("files.createDirectory"),
      checkDirectory: quick("files.checkDirectory"),
      storage: quick("files.storage"),
      pickTorrents: waiting("files.pickTorrents"),
      submitTorrents: waiting("files.submitTorrents"),
      readText: waiting("files.readText"),
      exportText: waiting("files.exportText"),
    },
    export: {
      pickTree: waiting("export.pickTree"),
      clearTree: quick("export.clearTree"),
      retry: quick("export.retry"),
    },
    permission: { status: quick("permission.status"), request: waiting("permission.request") },
    system: {
      openSettings: quick("system.openSettings"),
      openUrl: quick("system.openUrl"),
      leave: quick("system.leave"),
      keepAwake: quick("system.keepAwake"),
      background: quick("system.background"),
    },
    tile: { request: waiting("tile.request") },
    clipboard: { read: quick("clipboard.read"), write: quick("clipboard.write") },
    app: { ready: quick("app.ready") },
    capture: { done: quick("capture.done") },
    notify: { test: quick("notify.test") },
    update: {
      status: quick("update.status"),
      check: waiting("update.check"),
      download: waiting("update.download"),
      cancel: quick("update.cancel"),
      install: waiting("update.install"),
      setChannel: waiting("update.setChannel"),
      skip: quick("update.skip"),
    },
    lan: { browse: { start: waiting("lan.browse.start"), stop: quick("lan.browse.stop") } },
    image: { pickAvatar: waiting("image.pickAvatar"), avatarData: quick("image.avatarData") },
    qr: { encode: quick("qr.encode"), share: waiting("qr.share") },
    browser: {
      available: quick("browser.available"),
      features: quick("browser.features"),
      download: quick("browser.download"),
      links: quick("browser.links"),
      configure: quick("browser.configure"),
      setScripts: quick("browser.setScripts"),
      saveFile: waiting("browser.saveFile"),
      discardFile: quick("browser.discardFile"),
      entry: quick("browser.entry"),
      requestDefault: waiting("browser.requestDefault"),
      setIcon: quick("browser.setIcon"),
      closeTab: quick("browser.closeTab"),
      clearData: quick("browser.clearData"),
    },
    plugins: {
      stage: waiting("plugins.stage"),
      staged: quick("plugins.staged"),
      forget: quick("plugins.forget"),
    },
    diagnostics: {
      collect: waiting("diagnostics.collect"),
      exportLogs: waiting("diagnostics.exportLogs"),
      sharedLogs: quick("diagnostics.sharedLogs"),
      pickSharedLogs: waiting("diagnostics.pickSharedLogs"),
    },
    log: { write: quick("log.write") },
  };
}
