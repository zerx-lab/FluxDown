// 一个通知渠道：名称、推送哪些事件、邮件的收件地址；已有的渠道还能发送测试与断开。
import type { JSX } from "nsh";
import { signal, untracked, View } from "nsh";
import { Haptics } from "nsh/mobile";
import { t, translate } from "../../i18n";
import { canSaveChannel, CLOUD_EVENTS, DEFAULT_CLOUD_EVENTS, initialEmailList, kindMeta } from "../../shared/webhooks";
import type { SheetControl, Sheets } from "../../shell";
import { confirm, OfflineNotice, usePageHost, useUnsaved } from "../../shell";
import { Banner, Button, Card, Field, Row, Sheet, Text } from "../../ui";
import { createEdits } from "./data";
import { overview, pushErrorText, sendTest } from "./push";
import { Recipients } from "./Recipients";

const NAME_MAX = 64;

export function ChannelSheet(props: { params: Sheets["pushChannel"]; sheet: SheetControl }): JSX.Element {
  const { kind, channelId } = untracked(() => props.params);
  const host = usePageHost();
  const cloud = untracked(() => overview(host));
  // 面板打开期间以填写的内容为准，推送来的更新不覆盖它。
  const channel = cloud?.channels.find(({ id }) => id === channelId) ?? null;
  const accountEmail = cloud?.accountEmail ?? "";
  const kindName = translate(kindMeta(kind)?.nameKey ?? kind);

  const edits = createEdits(host, { describe: pushErrorText(host), open: () => props.sheet.open });
  const name = signal(channel?.name ?? kindName);
  const events = signal<readonly string[]>(channel?.events ?? DEFAULT_CLOUD_EVENTS);
  const addresses = signal(kind === "email" ? initialEmailList(channel, accountEmail) : []);
  const tested = signal(false);
  const gone = channelId !== null && channel === null;
  const locked = () => host.data.readonly() || edits.pending();
  const title = () => t(channel === null ? "appPushConnect" : "appPushEdit", { kind: kindName });
  const content = () => JSON.stringify([name().trim(), [...events()].sort(), addresses()]);
  const original = untracked(content);
  /** 正在添加、还没加进列表的收件地址。 */
  const adding = signal("");
  const unfinished = signal(false);
  const dirty = () => content() !== original || adding().trim() !== "";
  useUnsaved(() => !gone && !edits.busy("save") && !edits.busy("remove") && dirty(), title);

  const save = async () => {
    if (untracked(adding).trim() !== "") {
      unfinished.set(true);
      Haptics.notification("error");
      return;
    }
    const ok = await edits.run("save", () => {
      const body = untracked(() => ({
        name: name().trim(),
        events: [...events()],
        ...(kind === "email" ? { addresses: addresses() } : {}),
      }));
      const { cloudNotify } = host.rpc.agent;
      return channel === null ? cloudNotify.createChannel({ kind, ...body }) : cloudNotify.updateChannel({ id: channel.id, ...body });
    });
    if (ok) props.sheet.onClose();
  };
  const test = async () => {
    if (channel === null) return;
    tested.set(false);
    if (!(await edits.run("test", () => sendTest(host, channel)))) return;
    Haptics.notification("success");
    tested.set(true);
  };
  const disconnect = async () => {
    if (channel === null) return;
    const agreed = await confirm({
      title: t("appPushDisconnectTitle", { name: channel.name }),
      message: t("appPushDisconnectMessage"),
      actions: [{ id: "go", label: t("cloudNotifyDisconnect"), destructive: true }],
    });
    if (agreed === null) return;
    if (await edits.run("remove", () => host.rpc.agent.cloudNotify.deleteChannel({ id: channel.id }))) props.sheet.onClose();
  };
  const toggleEvent = (wire: string, on: boolean) =>
    // 按固定次序保存，与其他客户端一致。
    events.update((all) => CLOUD_EVENTS.map((event) => event.wire).filter((item) => (item === wire ? on : all.includes(item))));

  return (
    <Sheet
      {...props.sheet}
      size="full"
      title={title()}
      footer={
        <Button
          block
          label={t("cloudNotifySave")}
          busy={edits.busy("save")}
          disabled={gone || locked() || !canSaveChannel(name(), events())}
          onPress={() => void save()}
          testID="push-channel-save"
        />
      }
      testID="push-channel"
    >
      <OfflineNotice />
      <If when={gone}>
        <Banner tone="warning" title={t("appPushChannelGone")} />
      </If>
      <If when={edits.error("save")}>{(error) => <Banner tone="error" title={t("appPushSaveFailed")} message={error()} />}</If>
      <Field
        label={t("cloudNotifyChannelName")}
        value={name()}
        onChange={(value) => name.set(value)}
        maxLength={NAME_MAX}
        disabled={edits.busy("save")}
        testID="push-channel-name"
      />
      <If when={kind === "email"}>
        <Recipients
          list={addresses}
          draft={adding}
          unfinished={unfinished}
          accountEmail={accountEmail}
          disabled={edits.busy("save")}
        />
      </If>
      <View class="gap-2 self-stretch">
        <Text variant="meta" weight="medium">
          {t("cloudNotifyEvents")}
        </Text>
        <Card>
          <Each of={CLOUD_EVENTS} key={({ wire }) => wire}>
            {(event) => (
              <Row
                title={translate(event().labelKey)}
                toggle={{ checked: events().includes(event().wire), onChange: (on) => toggleEvent(event().wire, on) }}
                readOnly={edits.busy("save")}
                testID={`push-event-${event().wire}`}
              />
            )}
          </Each>
        </Card>
        <If when={events().length === 0}>
          <Text variant="meta" tone="destructive">
            {t("cloudNotifyEventsEmpty")}
          </Text>
        </If>
      </View>
      <If when={channel !== null}>
        <Card>
          <Row
            title={t("cloudNotifyTest")}
            // 测试发的是已保存的内容。
            description={dirty() ? t("appPushTestSaveFirst") : tested() ? t("cloudNotifyTestOk") : undefined}
            icon="bell-ring"
            accessory="none"
            readOnly={dirty() || (locked() && !edits.busy("test"))}
            busy={edits.busy("test")}
            error={dirty() ? null : edits.error("test")}
            onPress={() => void test()}
            testID="push-channel-test"
          />
          <Row
            title={t("cloudNotifyDisconnect")}
            icon="unlink"
            tone="destructive"
            accessory="none"
            readOnly={locked() && !edits.busy("remove")}
            busy={edits.busy("remove")}
            error={edits.error("remove")}
            onPress={() => void disconnect()}
            testID="push-channel-disconnect"
          />
        </Card>
      </If>
    </Sheet>
  );
}
