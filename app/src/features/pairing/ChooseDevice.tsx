// 选对方：自动发现的在上，手动地址始终可用。
import type { JSX } from "nsh";
import { cleanup, signal, View } from "nsh";
import { t } from "../../i18n";
import { hosts } from "../../store";
import { Button, Field, Row, Section, Text } from "../../ui";
import type { Discovery, FoundDevice } from "../devices/discovery";
import { LocalNetworkNotice } from "../devices/LocalNetworkNotice";
import { parseEndpoint } from "./endpoint";
import { localDevice } from "./local";
import { platformIcon, Progress } from "./parts";
import { savedHost, saveRefused } from "./save";

export interface Choice {
  name: string;
  address: string;
  /** 手动输入的地址在配对之前不知道。 */
  fingerprint: string | null;
}

/** 多久还没有结果就给出排查办法；搜索仍在继续。 */
const SEARCH_MS = 8_000;

/** 控制权限已被对方撤销，旧的配对不能再用：要重新配对。 */
export function needsRepair(fingerprint: string): boolean {
  const host = savedHost(fingerprint);
  return (host !== undefined && hosts.failure(host.id)?.code === "unauthorized") || saveRefused(fingerprint);
}

export function ChooseDevice(props: {
  discovery: Discovery;
  /** 正在重新查找地址的已配对设备：找到即连接，不用配对码。 */
  seeking: string | null;
  onChoose: (choice: Choice) => void;
}): JSX.Element {
  const slow = signal(false);
  const timer = setTimeout(() => slow.set(true), SEARCH_MS);
  cleanup(() => clearTimeout(timer));

  const address = signal("");
  const invalid = signal(false);
  const submit = () => {
    const parsed = parseEndpoint(address());
    invalid.set(parsed === null);
    if (parsed !== null) props.onChoose({ name: parsed.host, address: address().trim(), fingerprint: null });
  };

  return (
    <View class="gap-6">
      <If when={props.seeking}>{(device) => <Text>{t("appPairSeeking", { device: device() })}</Text>}</If>
      <LocalNetworkNotice discovery={props.discovery} />
      <If when={props.discovery.devices().length > 0 || props.discovery.state() === "searching"}>
        <Section title={t("localPairingNearbyTitle")} plain={props.discovery.devices().length === 0}>
          <If
            when={props.discovery.devices().length > 0}
            else={<Progress text={t("localPairingDiscovering")} detail={slow() ? t("localPairingNoDevices") : undefined} />}
          >
            <Each of={props.discovery.devices()} key={(device) => device.address}>
              {(device) => <FoundRow device={device()} onChoose={props.onChoose} />}
            </Each>
          </If>
        </Section>
      </If>
      <View class="gap-3">
        <Field
          label={t("localPairingAddressLabel")}
          value={address()}
          onChange={(value) => {
            address.set(value);
            invalid.set(false);
          }}
          kind="url"
          placeholder="192.168.1.20:17800"
          hint={t("localPairingAddressHint")}
          error={invalid() ? t("localPairingAddressInvalid") : null}
          clearable
          returnKey="next"
          onSubmit={submit}
          testID="pairing-address"
        />
        <Button variant="secondary" block label={props.seeking === null ? t("appPairNext") : t("mobileHostConnect")} disabled={address().trim() === ""} onPress={submit} testID="pairing-next" />
      </View>
    </View>
  );
}

function FoundRow(props: { device: FoundDevice; onChoose: (choice: Choice) => void }): JSX.Element {
  const saved = () => {
    const { fingerprint } = props.device;
    return fingerprint !== null && savedHost(fingerprint) !== undefined && !needsRepair(fingerprint);
  };
  const paired = () => props.device.fingerprint !== null && localDevice(props.device.fingerprint) !== undefined;
  return (
    <Row
      title={props.device.name}
      description={props.device.address}
      icon={platformIcon(props.device.platform)}
      value={saved() ? t("appPairSaved") : paired() ? t("localDevicePairedTag") : undefined}
      readOnly={saved()}
      onPress={() => props.onChoose({ name: props.device.name, address: props.device.address, fingerprint: props.device.fingerprint })}
      testID={`pairing-found:${props.device.address}`}
    />
  );
}
