// 「下载到」：选一台主机，或勾几台能接收链接的设备。改目标不影响其他输入。
import type { JSX } from "nsh";
import { untracked } from "nsh";
import { LOCAL_HOST_ID } from "../../../bridge";
import { t } from "../../../i18n";
import { hosts } from "../../../store";
import { Row, Section, Sheet } from "../../../ui";
import { hostLine } from "../../devices/connection";
import { offlineDispatch } from "../../remote/commands";
import type { DeviceTarget } from "../destinations";
import type { NewTaskForm } from "../form";
import { ChoiceRow } from "./ChoiceRow";

export function DestinationSheet(props: { open: boolean; form: NewTaskForm; onClose: () => void }): JSX.Element {
  const hostId = () => {
    const destination = props.form.destination();
    return destination.kind === "host" ? destination.hostId : null;
  };
  const devices = () => {
    const destination = props.form.destination();
    return destination.kind === "devices" ? destination.values : [];
  };
  const toggle = (value: string, checked: boolean) => {
    const others = untracked(devices).filter((item) => item !== value);
    const next = checked ? [...others, value] : others;
    // 一台都不勾就回到这部手机当前管理的主机。
    props.form.setDestination(next);
  };
  return (
    <Sheet open={props.open} onClose={props.onClose} title={t("downloadTo")} testID="destination-sheet">
      <Section title={t("appDevicesHosts")}>
        <Each of={hosts.list()} key={(host) => host.id}>
          {(host) => (
            <ChoiceRow
              title={hosts.name(host().id)}
              description={hostLine(host().id)}
              selected={hostId() === host().id}
              readOnly={props.form.busy()}
              onSelect={() => {
                props.form.setDestination([`host:${host().id}`]);
                props.onClose();
              }}
              testID={`destination-${host().id}`}
            />
          )}
        </Each>
      </Section>
      <If when={props.form.devices().length > 0}>
        <Section title={t("appNewSendToDevices")} description={t("appNewSendToDevicesHint")}>
          <Each of={props.form.devices()} key={(device) => device.value}>
            {(device) => (
              <Row
                title={device().name}
                description={routeText(device())}
                readOnly={props.form.busy() || (offlineDispatch(device()) === "blocked" && !devices().includes(device().value))}
                toggle={{ checked: devices().includes(device().value), onChange: (checked) => toggle(device().value, checked) }}
                testID={`destination-${device().value}`}
              />
            )}
          </Each>
        </Section>
      </If>
    </Sheet>
  );
}

/** 怎样送到；不由这部手机发时先写明由谁发。 */
function routeText(device: DeviceTarget): string {
  const reach = reachText(device);
  return device.via === LOCAL_HOST_ID ? reach : `${t("appNewSentVia", { host: hosts.name(device.via) })} · ${reach}`;
}

function reachText(device: DeviceTarget): string {
  const offline = offlineDispatch(device);
  if (offline !== null) return offline === "blocked" ? t("appRemoteOffline", { device: device.name }) : t("downloadToOfflineHint");
  return t(device.linkFingerprint !== null && device.linkOnline === true ? "appDeviceViaLan" : "appDeviceViaAccount");
}
