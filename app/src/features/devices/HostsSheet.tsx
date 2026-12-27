// 切换主机面板（DESIGN §3.3）：全部主机与各自状态，点选即切换；进展与失败原因都写在那一行，换成功才关闭。
import type { JSX } from "nsh";
import { View } from "nsh";
import { Haptics } from "nsh/mobile";
import { t } from "../../i18n";
import { router, type SheetControl } from "../../shell";
import { hosts, session, type HostEntry } from "../../store";
import { Button, Icon, IconButton, Row, Sheet, StatusDot } from "../../ui";
import { CONNECTION_TONES, connectionOf, hostLine } from "./connection";
import { useHostChecks } from "./info";
import { type HostSwitch, useHostSwitch } from "./switching";

export function HostsSheet(props: { sheet: SheetControl }): JSX.Element {
  useHostChecks(() => props.sheet.open);
  const switcher = useHostSwitch(() => props.sheet.open);
  const close = () => props.sheet.onClose();

  return (
    <Sheet
      {...props.sheet}
      title={t("mobileHostSwitchTitle")}
      description={t("mobileHostSwitchSub")}
      padded={false}
      footer={
        <Button
          block
          variant="secondary"
          icon="plus"
          label={t("mobileHostAdd")}
          onPress={() => {
            router.present({ name: "addHost", purpose: "manage" });
            close();
          }}
          testID="hosts-add"
        />
      }
      testID="hosts-sheet"
    >
      <Each of={hosts.list()} key={(host) => host.id}>
        {(host) => <HostChoice host={host()} switcher={switcher} onClose={close} />}
      </Each>
    </Sheet>
  );
}

function HostChoice(props: { host: HostEntry; switcher: HostSwitch; onClose: () => void }): JSX.Element {
  const id = () => props.host.id;
  const current = () => session.hostId() === id();
  const switching = () => session.switching() === id();
  const choose = async () => {
    Haptics.selection();
    if (await props.switcher.run(id())) props.onClose();
  };
  return (
    <Row
      title={props.host.name}
      titleLines={2}
      description={switching() ? t("mobileHostSwitching", { name: props.host.name }) : hostLine(id())}
      error={props.switcher.failure(id())}
      leading={<StatusDot status={CONNECTION_TONES[connectionOf(id())]} />}
      selected={current()}
      busy={switching()}
      accessory="none"
      onPress={() => void choose()}
      control={
        <View class="flex-row items-center gap-1">
          <If when={current()}>
            <View accessibilityElementsHidden>
              <Icon name="check" tone="primary" />
            </View>
          </If>
          <IconButton
            icon="info"
            tone="muted"
            label={t("appHostManage", { name: props.host.name })}
            onPress={() => {
              router.open({ name: "host", hostId: id() }, "devices");
              props.onClose();
            }}
          />
        </View>
      }
      testID={`host-choice:${props.host.id}`}
    />
  );
}
