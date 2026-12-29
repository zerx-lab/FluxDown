// 设置 › 插件 › 外部组件：主机上 FFmpeg / yt-dlp 的状态、版本、安装、更新与卸载。
// 能不能在应用里装以主机回报的 `managedSupported` 为准，装不了的只说明，不给按钮。
import type { JSX } from "nsh";
import { effect, signal, untracked, View } from "nsh";
import { LOCAL_HOST_ID } from "../../../bridge";
import { fmt, t } from "../../../i18n";
import type { ComponentKind } from "../../../shared/protocol";
import { confirm, OfflineNotice, usePageActive, usePageHost } from "../../../shell";
import { Banner, Button, Page, ProgressLine, Row, Section, SelectSheet, Text } from "../../../ui";
import { componentsOf, type ManagedComponent } from "./managed";
import { COMPONENT_TITLES } from "./Missing";

const DESCRIPTIONS = { ffmpeg: "componentsFfmpegDesc", ytdlp: "componentsYtdlpDesc" } as const;

export function ComponentsPage(): JSX.Element {
  const host = usePageHost();
  const store = componentsOf(host);
  store.follow();
  return (
    <Page title={t("appPluginComponentsTitle")} variant="pushed">
      <OfflineNotice />
      <Text variant="meta" tone="muted">
        {t("appPluginComponentsHost", { host: host.name() })}
      </Text>
      <Component kind="ffmpeg" component={store.ffmpeg} />
      <Component kind="ytdlp" component={store.ytdlp} />
    </Page>
  );
}

const SOURCES: Readonly<Record<string, "componentsSourceManual" | "componentsSourceManaged" | "componentsSourceSystem">> = {
  manual: "componentsSourceManual",
  managed: "componentsSourceManaged",
  system: "componentsSourceSystem",
};

function Component(props: { kind: ComponentKind; component: ManagedComponent }): JSX.Element {
  const host = usePageHost();
  const active = usePageActive();
  const choosing = signal(false);
  const { kind, component } = untracked(() => props);
  const status = () => host.data.daemonField("components")?.find((item) => item.component === kind)?.status;
  const title = () => t(COMPONENT_TITLES[kind]);
  const busy = () => component.installing() !== null || component.uninstalling();
  const supported = () => status()?.managedSupported === true;
  // 页面看得见、能装时取一次版本列表，之后只按「刷新」重取。
  effect(() => {
    if (!active() || host.data.readonly() || !supported()) return;
    untracked(() => {
      if (component.versions() === null) void component.fetchVersions();
    });
  });

  const state = () => {
    const current = status();
    if (current === undefined) return t("componentsStatusLoading");
    if (current.source === "none") return t("appPluginComponentMissing");
    return current.version === "" ? t("componentsAvailable") : `${t("componentsAvailable")} · v${current.version}`;
  };
  const where = () => {
    const current = status();
    const key = SOURCES[current?.source ?? ""];
    return current === undefined || key === undefined ? undefined : `${t(key)} · ${current.path}`;
  };
  const cannot = () =>
    host.hostId === LOCAL_HOST_ID ? t("appPluginComponentPhone") : t("appPluginComponentUnsupported", { host: host.name() });
  const uninstall = async () => {
    const answer = await confirm({
      title: t("appPluginComponentUninstallTitle", { name: title(), host: host.name() }),
      message: t("componentsUninstallConfirmMsg", { name: title() }),
      actions: [{ id: "uninstall", label: t("componentsUninstallButton"), destructive: true }],
    });
    if (answer !== null) await component.uninstall();
  };

  return (
    <View class="gap-3 self-stretch" testID={`component-${kind}`}>
      <Section title={title()} footer={t(DESCRIPTIONS[kind])}>
        <Row title={state()} description={where()} />
        <If when={status()?.managedSupported === false}>
          <Row title={cannot()} icon="info" testID={`component-unsupported-${kind}`} />
        </If>
        <If when={supported()}>
          <Row
            title={t("appMaintenanceVersion")}
            value={component.selected() === null ? undefined : `v${component.selected()}`}
            description={component.versions()?.loading ? t("componentsVersionsLoading") : undefined}
            error={component.versions()?.error}
            accessory="menu"
            readOnly={busy() || (component.versions()?.list.length ?? 0) === 0}
            onPress={() => choosing.set(true)}
            testID={`component-version-${kind}`}
          />
          <If when={component.versions()?.error}>
            <Row
              title={t("componentsRetryVersions")}
              tone="primary"
              icon="refresh-cw"
              accessory="none"
              readOnly={host.data.readonly()}
              onPress={() => void component.fetchVersions()}
            />
          </If>
        </If>
      </Section>
      <If when={component.installing()}>
        {(progress) => (
          <View class="gap-1 self-stretch" testID={`component-progress-${kind}`}>
            <ProgressLine
              value={progress().total > 0 ? progress().downloaded / progress().total : null}
              accessibilityLabel={t("componentsInstalling")}
            />
            <Text variant="meta" tone="muted" numeric>
              {`${t("componentsInstalling")} ${fmt.bytes(progress().downloaded)} / ${progress().total > 0 ? fmt.bytes(progress().total) : t("componentsInstallUnknownSize")}`}
            </Text>
          </View>
        )}
      </If>
      <If when={component.error()}>{(message) => <Banner tone="error" title={message()} />}</If>
      <If when={supported()}>
        <Button
          label={t(status()?.managedVersion ? "componentsReinstallButton" : "componentsInstallButton")}
          variant="tonal"
          busy={component.installing() !== null}
          disabled={host.data.readonly() || component.uninstalling()}
          onPress={() => void component.install()}
          testID={`component-install-${kind}`}
        />
      </If>
      <If when={status()?.managedVersion}>
        {(version) => (
          <View class="gap-1 self-stretch">
            <Text variant="meta" tone="muted">
              {t("componentsManagedVersionLabel", { version: version() })}
            </Text>
            <Button
              label={t("componentsUninstallButton")}
              variant="secondary"
              busy={component.uninstalling()}
              disabled={host.data.readonly() || component.installing() !== null}
              onPress={() => void uninstall()}
              testID={`component-uninstall-${kind}`}
            />
          </View>
        )}
      </If>
      <SelectSheet
        open={choosing()}
        onClose={() => choosing.set(false)}
        title={t("componentsVersionSelectPlaceholder")}
        options={(component.versions()?.list ?? []).map((version) => ({ key: version, label: `v${version}` }))}
        selected={component.selected()}
        onSelect={(version) => component.selected.set(version)}
      />
    </View>
  );
}