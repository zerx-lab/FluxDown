// 主机页里与这台主机配对的设备。名册在主机上，重命名与解除都由它来做，与手机自己的配对名册无关。
import type { JSX } from "nsh";
import { cleanup, signal, untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import { t } from "../../i18n";
import { CAPABILITY_AGENT_DEVICE_LINK, type LinkDeviceInfo } from "../../shared/protocol";
import { confirm, router, toast, usePageActive } from "../../shell";
import { type HostEntry, session } from "../../store";
import { animateNextUpdate } from "../../theme";
import { type ActionEntry, ActionMenu, IconButton, Row, Section } from "../../ui";
import { platformIcon, platformName } from "../pairing/parts";
import { failureText, presenceText } from "../remote/device";
import { answerLost, type HostLink } from "./link";
import type { Phone } from "./phone";
import { useThisPhone } from "./thisPhone";

const NONE: readonly LinkDeviceInfo[] = [];

export function PairedDevices(props: { host: HostEntry; link: HostLink; phone: Phone }): JSX.Element {
  const isThisPhone = useThisPhone(props.phone);
  const devices = () => props.link.data()?.agentField("linkedDevices") ?? NONE;
  /** 被主机拒绝之后，手里的名册不再可信，也什么都做不了。 */
  const shown = () =>
    props.link.data()?.hello()?.capabilities.includes(CAPABILITY_AGENT_DEVICE_LINK) === true && props.link.error()?.code !== "unauthorized";
  return (
    <If when={shown()}>
      <Section title={t("appHostPaired")} testID="host-paired">
        <If when={devices().length > 0} else={<Row title={t("linkedDevicesEmpty")} readOnly />}>
          <Each of={devices()} key={(device) => device.fingerprint}>
            {(device) => <PairedRow host={props.host} link={props.link} device={device()} self={isThisPhone(device())} />}
          </Each>
        </If>
      </Section>
    </If>
  );
}

function PairedRow(props: { host: HostEntry; link: HostLink; device: LinkDeviceInfo; self: boolean }): JSX.Element {
  const active = usePageActive();
  /** 从确认解除到这一行离开名册；没有解除时复原。 */
  const removing = signal(false);
  // 名册由主机推送，可能先于答复到达，所以在这一行离开时才让那次更新带过渡。离开页面不算。
  cleanup(() => {
    if (removing() && active()) animateNextUpdate();
  });
  const readonly = () => props.link.data()?.readonly() !== false;
  const line = () => {
    const { platform, online, grantsControl, revoked } = props.device;
    const name = platform ? platformName(platform) : "";
    if (revoked) return [name, t("linkedDeviceRevokedTag")].filter(Boolean).join(" · ");
    // 主机探测不到手机，会一直说它离线。
    const state = props.self ? t("appHostPairedSelf") : presenceText(readonly() ? null : online);
    return [name, state, grantsControl ? t("appHostPairedControls") : ""].filter(Boolean).join(" · ");
  };

  const unpair = async () => {
    const host = props.host;
    const device = props.device;
    const self = props.self;
    if (!device.revoked) {
      const choice = await confirm({
        title: t("appHostUnpairTitle", { host: host.name, device: device.name }),
        message: consequences(host, device, self),
        actions: [{ id: "remove", label: t("linkedDeviceRemove"), destructive: true }],
      });
      if (choice === null) return;
    }
    const rpc = untracked(() => props.link.rpc());
    if (rpc === null) {
      fail(t("appHostNotSent", { name: host.name }));
      return;
    }
    removing.set(true);
    try {
      await rpc.agent.link.remove({ fingerprint: device.fingerprint });
    } catch (error) {
      // 解除的是这部手机时，主机随即断开这条连接，答复多半收不到。再连被拒绝就是已经解除，主机页会说明。
      const done = self && answerLost(error) && (await session.probe(host.id))?.code === "unauthorized";
      if (done) return;
      removing.set(false);
      fail(failureText(error, host.name));
    }
  };

  const items = (): ActionEntry[] => {
    if (props.device.revoked) {
      return [{ id: "forget", label: t("appDeviceForget"), icon: "trash-2", destructive: true, onSelect: () => void unpair() }];
    }
    const rename = () =>
      router.present({ name: "renameDevice", target: `link:${props.device.fingerprint}`, hostId: props.host.id });
    return [
      { id: "rename", label: t("linkedDeviceRename"), icon: "pencil", onSelect: rename },
      "divider",
      { id: "unpair", label: t("linkedDeviceRemove"), icon: "unlink", destructive: true, onSelect: () => void unpair() },
    ];
  };

  return (
    <Row
      title={props.device.name}
      titleLines={2}
      description={line()}
      icon={platformIcon(props.device.platform)}
      busy={removing()}
      control={
        <ActionMenu
          title={props.device.name}
          items={items()}
          trigger={
            <IconButton
              icon="ellipsis"
              tone="muted"
              label={t("appPairMore", { device: props.device.name })}
              disabled={readonly() || removing()}
              testID={`host-paired-more:${props.device.fingerprint}`}
            />
          }
        />
      }
      testID={`host-paired:${props.device.fingerprint}`}
    />
  );
}

function consequences({ name, linkFingerprint }: HostEntry, device: LinkDeviceInfo, self: boolean): string {
  if (self) return t(linkFingerprint === null ? "appHostUnpairSelfKept" : "appHostUnpairSelf", { host: name });
  const lines = [t("linkedDeviceRemoveDesc", { name: device.name })];
  if (device.grantsControl) lines.push(t("appHostUnpairControl", { host: name }));
  return lines.join("\n");
}

function fail(text: string): void {
  Haptics.notification("error");
  toast.show({ tone: "error", text });
}
