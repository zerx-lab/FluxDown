// 插件页面：标题栏是应用的，写视图标题，插件命令收在「更多」；标题栏以下全部交给插件（DESIGN §17.4）。
import type { JSX } from "nsh";
import { computed, View } from "nsh";
import { t } from "../../../i18n";
import { HostScoped, OfflineNotice, useClosePage, usePageHost } from "../../../shell";
import { type ActionEntry, type BarAction, Page, PAGE_MARGIN } from "../../../ui";
import { paletteCommands } from "./commands";
import { PluginSurface } from "./PluginSurface";
import { oneLine } from "./text";

/** 在电脑端与 Web 上是对话框或窗口的视图：插件可以自己关掉，手机上就是关掉这一页。 */
const CLOSABLE: Readonly<Record<string, true>> = { auth: true, settings: true, window: true };

export function PluginViewPage(props: { params: { identity: string; view: string } }): JSX.Element {
  return <HostScoped>{() => <Screen identity={props.params.identity} view={props.params.view} />}</HostScoped>;
}

function Screen(props: { identity: string; view: string }): JSX.Element {
  const host = usePageHost();
  const plugin = computed(() => host.data.daemonField("plugins")?.find((item) => item.identity === props.identity));
  const declared = () => plugin()?.contributions.views.find((item) => item.id === props.view);
  const title = () => oneLine(declared()?.title || plugin()?.name || props.identity);
  const close = useClosePage();

  const actions = computed((): BarAction[] | undefined => {
    const found = plugin();
    const commands = found === undefined ? [] : paletteCommands(host, found);
    if (commands.length === 0) return undefined;
    const offline = host.data.readonly() ? t("appActionOffline") : undefined;
    const menu = commands.map((command): ActionEntry => ({
      id: command.id,
      label: command.label,
      disabled: offline !== undefined,
      detail: offline,
      onSelect: command.run,
    }));
    return [{ id: "plugin-more", icon: "ellipsis", label: t("moreActions"), menu }];
  });

  return (
    <Page variant="pushed" title={title()} actions={actions()} scroll={false} padded={false}>
      {/* 内容自己滚动的页面不显示 `banner`。 */}
      <If when={host.data.readonly()}>
        <View class={`pt-1 pb-3 ${PAGE_MARGIN}`}>
          <OfflineNotice />
        </View>
      </If>
      <PluginSurface
        identity={props.identity}
        view={props.view}
        inset
        onClose={CLOSABLE[declared()?.location ?? ""] ? close : undefined}
      />
    </Page>
  );
}
