// 插件界面宿主（CONTRACT §3.13）：按视图声明选插件自带界面（`nsh`）、可移植视图（`portable`）或旧桌面
// 脚本（`desktop`），选用顺序与 Web 相同。插件停用、卸载、撤销授权时显示原因并停止界面；主机断线时保留
// 画面。只在 `HostScoped` 或随主机走的面板里使用，界面属于那台主机。
import type { JSX } from "nsh";
import { cleanup, computed, Scroll, signal, untracked, View } from "nsh";
import { BridgeError, LOCAL_HOST_ID } from "../../../bridge";
import { type MessageKey, t } from "../../../i18n";
import { reasonOf, usePageHost } from "../../../shell";
import { pluginGrants, pluginUsable, viewRoutes } from "../../../shared/pluginView";
import type { PluginDto } from "../../../shared/protocol";
import { errorMessage, RpcError } from "../../../shared/reducer";
import { session } from "../../../store";
import { PAGE_MARGIN, Text } from "../../../ui";
import { auditFor, reachable, surfaceBridge } from "./bridgeHost";
import { NativeFrame } from "./NativeFrame";
import { builtinRoutes, surfaceEffects } from "./navigate";
import { type PreparedPackage, preparePackage } from "./package";
import { Loading, Stopped } from "./parts";
import { PortableView } from "./PortableView";

export interface PluginSurfaceProps {
  identity: string;
  view: string;
  /** 任务详情分段传入的任务。 */
  taskId?: string;
  /** 承载容器的关闭处理（面板等）；不传表示无可关闭容器。 */
  onClose?: () => void;
  /** 整页打开：给可移植视图加页边距（渲染器不自带，PC 与 Web 同样由宿主给）。 */
  inset?: boolean;
}

/** 旧桌面脚本按电脑窗口排版：先给 720，内容仍放不下时按它报的宽度加宽，最多到上限。 */
const DESKTOP_WIDTH = 720;
const DESKTOP_WIDTH_MAX = 2560;

type State =
  | { key: "loading" }
  | { key: string; kind: "stopped"; reason: MessageKey; detail?: string }
  | { key: string; kind: "portable" | "package"; plugin: PluginDto };

/** 插件不能运行的原因。 */
function stoppedReason(plugin: PluginDto): MessageKey {
  if (!plugin.enabled) {
    if (plugin.disabledReason === "Revoked") return "pluginDisabledRevoked";
    return plugin.disabledReason === "CircuitBreaker" ? "pluginDisabledCircuitBreaker" : "pluginDisabledManual";
  }
  return plugin.loadStatus === "Loaded" ? "pluginDisabledConsentRequired" : "pluginLoadStatusFailed";
}

function stateOf(plugins: readonly PluginDto[] | undefined, identity: string, view: string): State {
  if (plugins === undefined) return { key: "loading" };
  const plugin = plugins.find((item) => item.identity === identity);
  const decl = plugin?.contributions.views.find((item) => item.id === view);
  if (plugin === undefined || decl === undefined) return { key: "gone", kind: "stopped", reason: "appPluginViewMissing" };
  if (!pluginUsable(plugin)) {
    const reason = stoppedReason(plugin);
    return { key: reason, kind: "stopped", reason, detail: plugin.name };
  }
  if (!decl.nsh && decl.portable) return { key: "portable", kind: "portable", plugin };
  // 插件包被替换后整个重建。
  return { key: `package:${plugin.packageRevision ?? 0}`, kind: "package", plugin };
}

export function PluginSurface(props: PluginSurfaceProps): JSX.Element {
  const host = usePageHost();
  const state = computed(() => stateOf(host.data.daemonField("plugins"), props.identity, props.view), {
    equals: (left, right) => left.key === right.key,
  });
  return (
    <View class="flex-1 self-stretch">
      <Each of={[state()]} key={(current) => `${props.identity}/${props.view}/${props.taskId ?? ""}/${current.key}`}>
        {(current) => {
          const shown = untracked(current);
          if (!("kind" in shown)) return <Loading />;
          if (shown.kind === "stopped") return <Stopped reason={t(shown.reason)} detail={shown.detail} />;
          if (shown.kind === "portable") {
            return (
              <View class={props.inset ? `flex-1 self-stretch pt-3 ${PAGE_MARGIN}` : "flex-1 self-stretch"}>
                <PortableView plugin={shown.plugin} view={props.view} taskId={props.taskId} onClose={props.onClose} />
              </View>
            );
          }
          return <PackageView plugin={shown.plugin} view={props.view} taskId={props.taskId} onClose={props.onClose} />;
        }}
      </Each>
    </View>
  );
}

interface PackageProps {
  plugin: PluginDto;
  view: string;
  taskId?: string;
  onClose?: () => void;
}

/** `nsh` 与旧桌面脚本：包落盘后交给外壳。「重新打开」换一个新的。 */
function PackageView(props: PackageProps): JSX.Element {
  const attempt = signal(0);
  return (
    <Each of={[attempt()]} key={(count) => count}>
      {() => (
        <PackageAttempt
          plugin={props.plugin}
          view={props.view}
          taskId={props.taskId}
          onClose={props.onClose}
          onReopen={() => attempt.update((count) => count + 1)}
        />
      )}
    </Each>
  );
}

function PackageAttempt(props: PackageProps & { onReopen: () => void }): JSX.Element {
  const host = usePageHost();
  const { plugin, view, taskId, closable } = untracked(() => ({
    plugin: props.plugin,
    view: props.view,
    taskId: props.taskId,
    closable: props.onClose !== undefined,
  }));
  const prepared = signal<PreparedPackage | null>(null);
  const failure = signal<string | null>(null);
  let alive = true;
  cleanup(() => (alive = false));
  preparePackage({ rpc: host.rpc, hostId: host.hostId, plugin, view }).then(
    (result) => {
      if (!alive) return;
      prepared.set(result);
      auditFor(host.rpc)(plugin.identity, "desktop.load", `${view}/${result.entry}`, "ok");
    },
    (error: unknown) => {
      if (!alive) return;
      // 取包与落盘的失败给出原因；兼容层合成入口的错误本身就是说明。
      const request = error instanceof RpcError || error instanceof BridgeError;
      failure.set(request ? reasonOf(error, host.name()) : errorMessage(error));
    },
  );

  return (
    <If
      when={failure()}
      else={
        <If when={prepared()} else={<Loading />}>
          {(result) => untracked(() => packaged(result()))}
        </If>
      }
    >
      {(message) => <Stopped reason={t("pluginViewError", { message: message() })} onReopen={props.onReopen} />}
    </If>
  );

  function packaged({ key, mode, networkHosts, privileged }: PreparedPackage): JSX.Element {
    const width = signal(DESKTOP_WIDTH);
    const routes = viewRoutes(plugin, builtinRoutes());
    const bridge = surfaceBridge(
      {
        identity: plugin.identity,
        privileged,
        routes,
        rpc: host.rpc,
        blocked: () => (untracked(() => reachable(() => session.current(), host)) ? null : t("appActionOffline")),
        audit: auditFor(host.rpc),
      },
      {
        ...surfaceEffects(closable ? () => props.onClose?.() : null),
        widen: (wanted) => width.set(Math.min(Math.max(wanted, untracked(width)), DESKTOP_WIDTH_MAX)),
      },
    );
    const frame = (
      <NativeFrame
        app={key}
        scope={`${host.hostId}/${plugin.identity}`}
        // 用户授权的是插件所在的那台主机；别的主机上的插件不能读这部手机的剪贴板。
        capabilities={JSON.stringify(pluginGrants(networkHosts, privileged && host.hostId === LOCAL_HOST_ID))}
        params={{ mode, identity: plugin.identity, view, taskId: taskId ?? null, closable, routes, privileged }}
        bridge={bridge}
        onError={(message) => failure.set(message)}
      />
    );
    if (mode !== "gpui") return frame;
    return (
      <View class="flex-1 gap-2 self-stretch">
        <Text variant="caption" tone="muted" class="px-4">
          {t("appPluginDesktopDesign")}
        </Text>
        {/* 脚本自己不留外边距,与 PC、Web 一样由宿主补。 */}
        <Scroll horizontal class="flex-1 self-stretch" contentClass="grow px-4 pb-4">
          <View class="flex-1" style={{ minWidth: width() }}>
            {frame}
          </View>
        </Scroll>
      </View>
    );
  }
}
