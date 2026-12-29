// API 服务：别的软件怎样连到这台主机。地址与密钥在前，四种接口各自开关。
import type { JSX } from "nsh";
import { effect, signal, untracked, View } from "nsh";
import { t } from "../../../i18n";
import type { GatewayPatchParams, GatewayStatusDto } from "../../../shared/protocol";
import { appVisible, confirm, reasonOf, router, toast, usePageActive, usePageHost } from "../../../shell";
import { CommitNumber, IconButton, Row, Section, Skeleton } from "../../../ui";
import { createEdits, type Edits } from "../../sync/data";
import { SettingItem } from "../app/focus";
import { useSaver } from "../host/saver";
import { baseUrl, changePort, copyPlain, copySecret, createKeyReader, type KeyReader } from "./gateway";
import { HostSettingsPage } from "./rows";

const MIN_PORT = 1024;
const MAX_PORT = 65535;
const MASK = "••••••••••••";

type Flag = "takeoverEnabled" | "jsonrpcEnabled" | "apiEnabled" | "mcpEnabled" | "corsEnabled" | "lanEnabled";

interface SectionProps {
  status: GatewayStatusDto;
  edits: Edits;
}

export function ApiPage(): JSX.Element {
  const host = usePageHost();
  const edits = createEdits(host, { describe: (error) => reasonOf(error, host.name()) });
  const reader = createKeyReader(host);
  const active = usePageActive();
  // 离开页面或应用退到后台，明文就收起来。
  effect(() => {
    if (!active() || !appVisible()) untracked(reader.hide);
  });
  return (
    <HostSettingsPage title={t("setPageApi")}>
      <If when={host.data.agentField("gateway")} else={<Skeleton height={240} />}>
        {(status) => (
          <>
            <AccessSection status={status()} edits={edits} reader={reader} />
            <InterfacesSections status={status()} edits={edits} reader={reader} />
            <ListenSection status={status()} edits={edits} />
          </>
        )}
      </If>
    </HostSettingsPage>
  );
}

function AccessSection(props: SectionProps & { reader: KeyReader }): JSX.Element {
  const host = usePageHost();
  const copyKey = async () => {
    const key = await props.reader.read();
    if (key) await copySecret(key);
  };
  const keyText = () => {
    if (!props.status.userTokenConfigured) return t("appApiKeyNone");
    return props.reader.shown() ?? MASK;
  };
  return (
    <Section title={t("appApiAccess")} footer={t("appApiAccessHint")}>
      <Row
        title={t("setApiServiceAddress")}
        description={baseUrl(host.hostId)}
        icon="globe"
        accessory="none"
        onPress={() => void copyPlain(untracked(() => baseUrl(host.hostId)))}
        accessibilityHint={t("appApiCopyAddress")}
        control={<IconButton icon="qr-code" label={t("appApiQrName")} onPress={() => router.present({ name: "apiAddress" })} testID="api-qr-open" />}
        testID="api-address"
      />
      <SettingItem id="api.token">
        <Row
          title={t("webAccessKey")}
          description={keyText()}
          icon="key-round"
          accessory="none"
          busy={props.reader.busy()}
          control={
            <If when={props.status.userTokenConfigured}>
              <View class="flex-row">
                <IconButton
                  icon={props.reader.shown() === null ? "eye" : "eye-off"}
                  label={t(props.reader.shown() === null ? "webShowKey" : "webHideKey")}
                  disabled={host.data.readonly() || props.reader.busy()}
                  onPress={() => (untracked(props.reader.shown) === null ? void props.reader.reveal() : props.reader.hide())}
                  testID="api-key-reveal"
                />
                <IconButton
                  icon="copy"
                  label={t("appApiKeyCopy")}
                  disabled={host.data.readonly() || props.reader.busy()}
                  onPress={() => void copyKey()}
                  testID="api-key-copy"
                />
              </View>
            </If>
          }
          testID="api-key"
        />
        <Row
          title={t(props.status.userTokenConfigured ? "appApiKeyChange" : "appApiKeySet")}
          icon="rotate-cw"
          readOnly={host.data.readonly()}
          onPress={() => {
            props.reader.hide();
            router.present({ name: "apiKey", hostId: host.hostId });
          }}
          testID="api-key-change"
        />
      </SettingItem>
    </Section>
  );
}

/** 一个开关；开着时下面列出地址与接法。 */
function FlagRow(props: SectionProps & { flag: Flag; title: string; description: string; onChange?: (on: boolean) => void }): JSX.Element {
  const host = usePageHost();
  const change = (on: boolean) => void props.edits.set(props.flag, on, () => host.rpc.agent.gateway.patch({ [props.flag]: on } as GatewayPatchParams));
  return (
    <SettingItem id={`api.${props.flag}`}>
      <Row
        title={props.title}
        description={props.description}
        toggle={{ checked: props.edits.value(props.flag, props.status[props.flag]), onChange: props.onChange ?? change }}
        error={props.edits.error(props.flag)}
        readOnly={host.data.readonly()}
        busy={props.edits.busy(props.flag)}
        testID={`api-${props.flag}`}
      />
    </SettingItem>
  );
}

function PathRow(props: { path: string; title?: string; testID: string }): JSX.Element {
  const host = usePageHost();
  const url = () => baseUrl(host.hostId) + props.path;
  return (
    <Row
      title={props.title ?? t("setApiServiceAddress")}
      description={url()}
      accessory="none"
      control={<IconButton icon="copy" label={t("appApiCopyAddress")} onPress={() => void copyPlain(untracked(url))} testID={props.testID} />}
    />
  );
}

/** 多数 MCP 客户端通用的写法。 */
const mcpConfig = (url: string, key: string): string =>
  JSON.stringify({ mcpServers: { fluxdown: { type: "http", url, headers: { Authorization: `Bearer ${key}` } } } }, null, 2);

function InterfacesSections(props: SectionProps & { reader: KeyReader }): JSX.Element {
  const host = usePageHost();
  const on = (flag: Flag) => props.edits.value(flag, props.status[flag]);
  const copyConfig = async () => {
    const key = await props.reader.read();
    if (key) await copySecret(mcpConfig(`${untracked(() => baseUrl(host.hostId))}/mcp`, key));
  };
  return (
    <>
      <Section title="aria2" footer={on("jsonrpcEnabled") ? t("appApiAria2Hint") : undefined}>
        <FlagRow status={props.status} edits={props.edits} flag="jsonrpcEnabled" title={t("setApiServiceJsonrpc")} description={t("setApiServiceJsonrpcDesc")} />
        <If when={on("jsonrpcEnabled")}>
          <PathRow path="/jsonrpc" testID="api-copy-jsonrpc" />
        </If>
      </Section>
      <Section title="MCP" footer={on("mcpEnabled") ? t("appApiMcpHint") : undefined}>
        <FlagRow status={props.status} edits={props.edits} flag="mcpEnabled" title={t("setApiServiceMcp")} description={t("setApiServiceMcpDesc")} />
        <If when={on("mcpEnabled")}>
          <PathRow path="/mcp" testID="api-copy-mcp" />
          <Row
            title={t("appApiMcpCopy")}
            description={t("appApiMcpCopyDesc")}
            icon="braces"
            accessory="none"
            busy={props.reader.busy()}
            readOnly={host.data.readonly()}
            onPress={() => void copyConfig()}
            testID="api-mcp-config"
          />
        </If>
      </Section>
      <Section title={t("appApiOther")}>
        <FlagRow status={props.status} edits={props.edits} flag="apiEnabled" title={t("setApiServiceApi")} description={t("setApiServiceApiDesc")} />
        <If when={on("apiEnabled")}>
          <PathRow path="/api/v1" testID="api-copy-api" />
        </If>
        <FlagRow status={props.status} edits={props.edits} flag="takeoverEnabled" title={t("setApiServiceTakeover")} description={t("setApiServiceTakeoverDesc")} />
        <FlagRow status={props.status} edits={props.edits} flag="corsEnabled" title={t("setApiServiceCorsAllowAll")} description={t("setApiServiceCorsAllowAllDesc")} />
      </Section>
    </>
  );
}

function ListenSection(props: SectionProps): JSX.Element {
  const host = usePageHost();
  const moving = signal(false);
  const saver = useSaver();
  const portError = signal<string | null>(null);
  const setPort = async (port: number) => {
    // 回车与失焦会各来一次。
    if (untracked(moving)) return;
    moving.set(true);
    portError.set(null);
    const from = untracked(() => props.status.port);
    const answer = await confirm({
      title: t("appApiPortTitle", { host: host.name(), port }),
      message: t("appApiPortMessage", { from }),
      actions: [{ id: "change", label: t("appApiPortChange") }],
    });
    const outcome = answer === null ? null : await changePort(host, from, port);
    moving.set(false);
    if (outcome === null) return;
    if (outcome.kind === "changed") toast.show({ tone: "success", text: t("apiServiceRestarted", { port }) });
    else {
      const reason = outcome.kind === "kept" || outcome.kind === "refused" ? outcome.reason : t(outcome.kind === "unsaved" ? "appApiPortUnsaved" : "appApiPortUnknown", { port, reason: outcome.reason });
      portError.set(reason);
      saver.tellIfGone(t("setApiServicePort"), reason);
    }
  };
  const setLan = async (on: boolean) => {
    // 手机就是从局域网连过来的，关掉之后连不回去。
    if (!on) {
      const answer = await confirm({
        title: t("appApiLanOffTitle", { host: host.name() }),
        message: t("appApiLanOffMessage"),
        actions: [{ id: "off", label: t("appApiLanOff"), destructive: true }],
      });
      if (answer === null) return;
    }
    await props.edits.set("lanEnabled", on, () => host.rpc.agent.gateway.patch({ lanEnabled: on }));
  };
  return (
    <Section title={t("appApiListen")} footer={props.status.portEditable ? t("apiServicePortRestartHint") : undefined}>
      <SettingItem id="api.port">
        <If
          when={props.status.portEditable}
          else={<Row title={t("setApiServicePort")} description={t("apiServicePortFixed")} value={String(props.status.port)} />}
        >
          <CommitNumber
            name="apiPort"
            label={t("setApiServicePort")} hint={t("setApiServicePortDesc")}
            min={MIN_PORT}
            max={MAX_PORT}
            value={props.status.port}
            error={portError()}
            disabled={moving()}
            readOnly={host.data.readonly()}
            onSave={(port) => void setPort(port)}
            testID="api-port"
          />
        </If>
      </SettingItem>
      <If when={props.status.portEditable}>
        <FlagRow
          status={props.status}
          edits={props.edits}
          flag="lanEnabled"
          title={t("setApiServiceLanEnable")}
          description={`${t("setApiServiceLanEnableDesc")}\n${t("apiServiceLanRestartHint")}`}
          onChange={(on) => void setLan(on)}
        />
      </If>
    </Section>
  );
}
