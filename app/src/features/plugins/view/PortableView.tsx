// 可移植视图：daemon 会话产出数据树，随包的渲染器画出来。会话、增量合并与重同步同 Web。
import type { JSX } from "nsh";
import { cleanup, computed, effect, signal, untracked } from "nsh";
import { language, t } from "../../../i18n";
import { type PageHost, reasonOf, toast, usePageHost } from "../../../shell";
import {
  frameRevisions,
  PortableSession,
  pluginGrants,
  type PortableFrame,
  viewError,
  ViewHub,
  viewRoutes,
} from "../../../shared/pluginView";
import type { PluginDto } from "../../../shared/protocol";
import { prefs, session } from "../../../store";
import { reachable, surfaceBridge } from "./bridgeHost";
import { NativeFrame } from "./NativeFrame";
import { builtinRoutes, openTarget, surfaceEffects } from "./navigate";
import { Loading, Stopped } from "./parts";

export interface PortableViewProps {
  plugin: PluginDto;
  view: string;
  taskId?: string;
  onClose?: () => void;
}

function hubFor(host: PageHost): ViewHub {
  return new ViewHub(
    {
      methods: host.rpc.daemon.plugin,
      toast: (error) => toast.show({ tone: "error", text: reasonOf(error, host.name()) }),
      describe: (error) => reasonOf(error, host.name()),
      navigate: openTarget,
      revisionOf: (identity) =>
        untracked(() => host.data.daemonField("plugins"))?.find((plugin) => plugin.identity === identity)?.packageRevision,
      watch: (hub) => host.data.onPluginEvent((event) => (event.type === "resync" ? hub.resyncAll() : hub.event(event))),
    },
    !untracked(() => host.data.readonly()),
  );
}

export function PortableView(props: PortableViewProps): JSX.Element {
  const host = usePageHost();
  const { plugin, view, taskId, closable } = untracked(() => ({
    plugin: props.plugin,
    view: props.view,
    taskId: props.taskId,
    closable: props.onClose !== undefined,
  }));
  const { identity } = plugin;
  const hub = hubFor(host);
  const remote = new PortableSession(hub, { identity, view, taskId, locale: untracked(language) });
  if (closable) remote.onRequestClose = () => props.onClose?.();
  const state = signal(remote.getState());
  cleanup(remote.subscribe(() => state.set(remote.getState())));
  effect(() => hub.connection(!host.data.readonly()));
  effect(() => hub.plugins(host.data.daemonField("plugins")));
  effect(() => remote.setLocale(language()));
  void remote.open();
  cleanup(() => remote.dispose());
  /** 原生组件起不来或已停止；重新打开时换一个新的。 */
  const broken = signal<string | null>(null);
  const reopen = (): void => {
    broken.set(null);
    // 停下的可能只是本机的渲染器，主机上的会话还在。
    void remote.reopen();
  };

  const revisionOf = frameRevisions();
  const frame = computed((): PortableFrame | undefined => {
    const { tree } = state();
    if (tree === null) return undefined;
    const error = viewError(tree);
    return {
      revision: revisionOf(tree),
      tree,
      banner: error === null ? null : t("pluginViewError", { message: error }),
      fileSizeUnits: prefs.get("appearance.file_size_units", "legacy") === "iec" ? "iec" : "legacy",
    };
  });
  const failure = computed(() => {
    const crashed = broken();
    if (crashed !== null) return t("pluginViewError", { message: crashed });
    const { phase, error } = state();
    if (phase === "closed") return t("pluginViewClosed");
    return phase === "failed" ? t("pluginViewError", { message: error ?? "" }) : null;
  });

  const routes = untracked(() => viewRoutes(plugin, builtinRoutes()));
  const bridge = surfaceBridge(
    {
      identity,
      privileged: false,
      routes,
      rpc: host.rpc,
      blocked: () => (untracked(() => reachable(() => session.current(), host)) ? null : t("appActionOffline")),
      portable: {
        event: (node, event) => remote.send(node, event as Parameters<PortableSession["send"]>[1]),
        image: async (id) => {
          const current = remote.sessionId;
          if (current === null) throw new Error(t("pluginViewClosed"));
          const { pngBase64 } = await host.rpc.daemon.plugin.viewImage({ session: current, id });
          return `data:image/png;base64,${pngBase64}`;
        },
      },
    },
    surfaceEffects(closable ? () => props.onClose?.() : null),
  );

  // 修订变化重开期间沿用上一帧，原生组件不重建。
  return (
    <If
      when={failure()}
      else={
        <If when={frame() !== undefined} else={<Loading />}>
          <NativeFrame
            app="portable"
            scope={`${host.hostId}/${identity}`}
            capabilities={JSON.stringify(pluginGrants([], false, ["fluxdown.*", "portable.*"]))}
            params={{ mode: "portable", identity, view, taskId: taskId ?? null, closable, routes, privileged: false }}
            bridge={bridge}
            frame={() => frame()!}
            onError={(message) => broken.set(message)}
          />
        </If>
      }
    >
      {(reason) => <Stopped reason={reason()} onReopen={reopen} />}
    </If>
  );
}
