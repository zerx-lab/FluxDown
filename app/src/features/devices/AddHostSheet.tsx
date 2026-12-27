// 添加设备（DESIGN §8）：先问目的。「管理」在这里填地址与密钥，真实连上才保存；「配对」交给配对面板。
import type { InputRef, JSX } from "nsh";
import { cleanup, signal, untracked, View } from "nsh";
import { Haptics } from "nsh/mobile";
import { t } from "../../i18n";
import { router, type SheetControl, type Sheets } from "../../shell";
import { drafts, type HostEntry, session } from "../../store";
import { Banner, type BannerProps, Button, Field, Row, Section, Sheet, Text } from "../../ui";
import { parseEndpoint } from "../pairing/endpoint";
import { PairingSheet } from "../pairing/PairingSheet";
import { platformIcon, Progress } from "../pairing/parts";
import { savedHost } from "../pairing/save";
import { addressHint, connectBanner } from "./address";
import { type FoundDevice, useDiscovery } from "./discovery";
import { LocalNetworkDenied, LocalNetworkNotice } from "./LocalNetworkNotice";
import { isUnreachable } from "./connection";
import { ADD_DRAFT, hostAt, type SaveOutcome, type SaveRequest, useHostSave } from "./saving";
import { useHostSwitch } from "./switching";

/** 多久还没有结果就给出排查办法；搜索仍在继续。 */
const SEARCH_MS = 8_000;

export function AddHostSheet(props: { params: Sheets["addHost"]; sheet: SheetControl }): JSX.Element {
  const purpose = untracked(() => props.params.purpose);
  if (purpose === "pair") return <PairingSheet params={{}} sheet={props.sheet} />;
  return <AddSheet asks={purpose === undefined} sheet={props.sheet} />;
}

/** 上次没填完的地址与名称；密钥不留。 */
function savedDraft(): { address: string; name: string } {
  const draft = drafts.read(ADD_DRAFT);
  const { address, name } = draft !== null && typeof draft === "object" && !Array.isArray(draft) ? draft : {};
  return { address: typeof address === "string" ? address : "", name: typeof name === "string" ? name : "" };
}

function openHost(hostId: string): void {
  router.open({ name: "host", hostId }, "devices");
}

function AddSheet(props: { asks: boolean; sheet: SheetControl }): JSX.Element {
  const draft = savedDraft();
  const address = signal(draft.address);
  const name = signal(draft.name);
  const key = signal("");
  /** 地址写法不对；按下连接时才提示。 */
  const malformed = signal(false);
  const added = signal<HostEntry | null>(null);
  const switcher = useHostSwitch(() => props.sheet.open);
  let keyInput: InputRef | undefined;

  const settled = (outcome: SaveOutcome, { verify }: SaveRequest) => {
    if ("host" in outcome) {
      drafts.write(ADD_DRAFT, null);
      key.set("");
    }
    if (!untracked(() => props.sheet.open)) return;
    if ("error" in outcome) {
      if (outcome.error.code === "unauthorized") keyInput?.focus();
    } else if (verify) {
      added.set(outcome.host);
    } else {
      openHost(outcome.host.id);
      props.sheet.onClose();
    }
  };
  const { busy, locked, problem, resumed, edited, start } = useHostSave(parseEndpoint(draft.address)?.endpoint, {
    visible: () => props.sheet.open,
    settled,
  });
  /** 草稿里的地址还在连接时直接看它，不再问目的。 */
  const asking = signal(untracked(() => props.asks) && resumed === undefined);

  const filling = () => !asking() && added() === null;
  const edit = (field: typeof address, value: string) => {
    field.set(value);
    malformed.set(false);
    edited();
    drafts.write(ADD_DRAFT, { address: untracked(address), name: untracked(name) });
  };
  const ask = () => {
    edited();
    asking.set(true);
  };
  const pick = (device: FoundDevice) => {
    Haptics.selection();
    edit(address, device.address);
    edit(name, device.name);
    keyInput?.focus();
  };

  /** 同一地址已经保存过。 */
  const duplicate = () => {
    const endpoint = parseEndpoint(address())?.endpoint;
    return endpoint === undefined ? undefined : hostAt(endpoint);
  };

  /** `verify` 为 false 只用于版本不同的主机：先存下来，再去更新较旧的一端。 */
  const connect = (verify = true) => {
    const parsed = parseEndpoint(untracked(address));
    if (parsed === null) {
      malformed.set(true);
      return;
    }
    const accessKey = untracked(key).trim();
    if (untracked(duplicate) !== undefined || accessKey === "") return;
    const typedName = untracked(name).trim();
    start({
      hostId: null,
      name: typedName || parsed.host,
      typedName,
      address: untracked(address),
      endpoint: parsed.endpoint,
      accessKey,
      verify,
    });
  };

  const pair = () => {
    const chosen = parseEndpoint(untracked(address));
    router.present({ name: "pairing", ...(chosen === null ? {} : { address: untracked(address).trim() }) });
    props.sheet.onClose();
  };

  const banner = (): BannerProps | null => {
    const existing = duplicate();
    if (existing !== undefined) {
      const open = () => {
        openHost(existing.id);
        props.sheet.onClose();
      };
      return {
        tone: "info",
        title: t("appPairSaved"),
        message: t("appAddDuplicate", { name: existing.name }),
        actions: [{ label: t("appHostManage", { name: existing.name }), onPress: open }],
      };
    }
    const error = problem();
    if (error === null || error.code === "unauthorized") return null;
    const save = { label: t("appAddSaveMismatch"), busy: busy(), onPress: () => connect(false) };
    return connectBanner(error, error.code === "protocolIncompatible" ? [save] : []);
  };

  const title = () => {
    const host = added();
    if (host !== null) return t("appAddDone", { name: host.name });
    return asking() ? t("addDeviceEntry") : t("mobileHostAdd");
  };

  const footer = (): JSX.Element | undefined => {
    const host = added();
    if (host !== null) return <Finish host={host} busy={session.switching() === host.id} onSwitch={() => void go(host.id)} onDone={() => props.sheet.onClose()} />;
    if (asking()) return undefined;
    return (
      <Button
        block
        label={t("localPairingConnect")}
        busy={busy()}
        disabled={address().trim() === "" || key().trim() === "" || duplicate() !== undefined}
        onPress={() => connect()}
        testID="add-host-connect"
      />
    );
  };
  const go = async (hostId: string) => {
    if (await switcher.run(hostId)) props.sheet.onClose();
  };

  return (
    <Sheet
      {...props.sheet}
      title={title()}
      description={asking() ? t("appAddPurpose") : added() === null ? undefined : t("appAddDoneHint")}
      leading={filling() && props.asks ? { id: "add-host-back", icon: "arrow-left", label: t("back"), disabled: locked(), onPress: ask } : undefined}
      footer={footer()}
      testID="add-host-sheet"
    >
      <If when={asking()}>
        <Section>
          <Row
            title={t("appAddManage")}
            description={t("appAddManageHint")}
            icon="server"
            onPress={() => asking.set(false)}
            testID="add-purpose-manage"
          />
          <Row
            title={t("appAddPair")}
            description={t("appAddPairHint")}
            icon="link"
            onPress={() => {
              router.present({ name: "pairing" });
              props.sheet.onClose();
            }}
            testID="add-purpose-pair"
          />
        </Section>
      </If>
      <If when={filling()}>
        <View class="gap-5">
          <Nearby active={() => props.sheet.open && filling()} address={address()} locked={locked()} onPick={pick} />
          <Field
            label={t("mobileHostAddress")}
            value={address()}
            onChange={(value) => edit(address, value)}
            kind="url"
            placeholder="192.168.1.20:17800"
            hint={addressHint(address())}
            error={malformed() ? t("localPairingAddressInvalid") : null}
            disabled={locked()}
            clearable
            returnKey="next"
            onSubmit={() => keyInput?.focus()}
            testID="add-host-address"
          />
          <Field
            label={t("webAccessKey")}
            value={key()}
            onChange={(value) => {
              key.set(value);
              edited();
            }}
            secret
            kind="code"
            autoComplete="current-password"
            hint={t("appAddKeyHint")}
            error={problem()?.code === "unauthorized" ? t("webLoginInvalidKey") : null}
            disabled={locked()}
            returnKey="go"
            onSubmit={() => connect()}
            ref={(input) => {
              keyInput = input;
            }}
            testID="add-host-key"
          />
          <Field
            label={t("mobileHostName")}
            value={name()}
            onChange={(value) => edit(name, value)}
            placeholder={parseEndpoint(address())?.host ?? t("mobileHostNamePlaceholder")}
            disabled={locked()}
            maxLength={64}
            clearable
            testID="add-host-name"
          />
          <If when={banner()}>{(shown) => <Banner {...shown()} />}</If>
          <LocalNetworkDenied unreachable={problem() !== null && isUnreachable(problem()!)} />
          <Button variant="ghost" icon="link" label={t("appAddUseCode")} disabled={locked()} onPress={pair} testID="add-host-use-code" />
        </View>
      </If>
      <If when={added()}>
        {(host) => (
          <If when={switcher.failure(host().id)}>
            {(reason) => <Banner tone="error" title={t("appHostUnreachable", { name: host().name })} message={reason()} />}
          </If>
        )}
      </If>
    </Sheet>
  );
}

function Finish(props: { host: HostEntry; busy: boolean; onSwitch: () => void; onDone: () => void }): JSX.Element {
  return (
    <View class="gap-2">
      <Button block label={t("appHostSwitch")} busy={props.busy} onPress={props.onSwitch} testID="add-host-switch" />
      <Button block variant="ghost" label={t("mobileViewDone")} onPress={props.onDone} testID="add-host-done" />
    </View>
  );
}

/** 同一网络里的主机：点选后填好地址，焦点移到密钥。 */
function Nearby(props: { active: () => boolean; address: string; locked: boolean; onPick: (device: FoundDevice) => void }): JSX.Element {
  const discovery = useDiscovery(untracked(() => props.active));
  const slow = signal(false);
  const timer = setTimeout(() => slow.set(true), SEARCH_MS);
  cleanup(() => clearTimeout(timer));
  const found = () => discovery.devices();
  return (
    <View class="gap-3">
      <LocalNetworkNotice discovery={discovery} />
      <If when={found().length > 0 || discovery.state() === "searching"}>
        <Section title={t("mobileAddHostDiscovered")} plain={found().length === 0}>
          <If
            when={found().length > 0}
            else={<Progress text={t("mobileAddHostSearching")} detail={slow() ? t("appAddNoneFound") : undefined} />}
          >
            <Each of={found()} key={(device) => device.address}>
              {(device) => (
                <NearbyRow device={device()} chosen={props.address === device().address} locked={props.locked} onPick={props.onPick} />
              )}
            </Each>
          </If>
        </Section>
      </If>
      <Text variant="meta" tone="muted">
        {t("appAddRemoteHint")}
      </Text>
    </View>
  );
}

function NearbyRow(props: { device: FoundDevice; chosen: boolean; locked: boolean; onPick: (device: FoundDevice) => void }): JSX.Element {
  const saved = () => props.device.fingerprint !== null && savedHost(props.device.fingerprint) !== undefined;
  return (
    <Row
      title={props.device.name}
      titleLines={2}
      description={props.device.address}
      icon={platformIcon(props.device.platform)}
      value={saved() ? t("appPairSaved") : undefined}
      selected={props.chosen}
      readOnly={saved() || props.locked}
      accessory="none"
      onPress={() => props.onPick(props.device)}
      testID={`add-host-found:${props.device.address}`}
    />
  );
}
