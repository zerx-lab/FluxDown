// 连接 Telegram：取得一次性链接，在 Telegram 里点 Start，这里轮询到绑定成功后关闭。
import type { JSX } from "nsh";
import { effect, signal, untracked, View } from "nsh";
import { Haptics } from "nsh/mobile";
import { native } from "../../bridge";
import { t, translate } from "../../i18n";
import type { CloudNotifyTelegramBindDto } from "../../shared/protocol";
import type { SheetControl } from "../../shell";
import { OfflineNotice, toast, usePageHost } from "../../shell";
import { Banner, Button, Sheet, Spinner, Text } from "../../ui";
import { createEdits } from "./data";
import { pushErrorText } from "./push";

const POLL_MS = 2000;

export function TelegramSheet(props: { sheet: SheetControl }): JSX.Element {
  const host = usePageHost();
  const edits = createEdits(host, { describe: pushErrorText(host), open: () => props.sheet.open });
  const bind = signal<CloudNotifyTelegramBindDto | null>(null);
  const expired = signal(false);
  const { cloudNotify } = host.rpc.agent;

  const start = () =>
    edits.load("start", async () => {
      bind.set(null);
      expired.set(false);
      bind.set(await cloudNotify.telegramBindStart());
    });
  void start();

  const bound = () => {
    // 新渠道随刷新出现在页面上；刷新失败时页面自己会说明。
    void cloudNotify.refresh().catch(() => null);
    Haptics.notification("success");
    props.sheet.onClose();
    toast.show({ tone: "success", text: t("appPushTelegramConnected") });
  };

  effect(() => {
    const current = bind();
    if (current === null || expired() || !props.sheet.open || host.data.readonly()) return;
    let live = true;
    let asking = false;
    const poll = async () => {
      if (asking) return;
      asking = true;
      // 从 Telegram 切回来时可能已过有效期，但绑定其实成功了，所以先问云端再看时间。
      const status = await cloudNotify.telegramBindStatus({ code: current.code }).then(
        (result) => result.status,
        () => "unknown",
      );
      asking = false;
      if (!live) return;
      if (status === "bound") {
        live = false;
        bound();
      } else if (status === "expired" || Date.parse(current.expiresAt) <= Date.now()) {
        expired.set(true);
      }
    };
    const timer = setInterval(() => void poll(), POLL_MS);
    return () => {
      live = false;
      clearInterval(timer);
    };
  });

  const link = () => bind()?.deepLink ?? "";
  const waiting = () => bind() !== null && !expired();
  const open = () => edits.load("open", () => native.system.openUrl({ url: untracked(link) }));
  const copy = () =>
    edits.load("open", async () => {
      await native.clipboard.write({ text: untracked(link) });
      Haptics.selection();
      copied.set(true);
    });
  const copied = signal(false);

  return (
    <Sheet
      {...props.sheet}
      title={t("appPushConnect", { kind: translate("cloudNotifyKindTelegram") })}
      description={t("appPushTelegramStep")}
      footer={
        <If
          when={expired() || edits.error("start") !== null}
          else={
            <>
              <Button
                block
                icon="external-link"
                label={t("cloudNotifyTelegramOpen")}
                disabled={!waiting()}
                onPress={() => void open()}
                testID="push-telegram-open"
              />
              <Button
                block
                variant="secondary"
                label={t(copied() ? "fileHashCopied" : "detailActionCopyLink")}
                disabled={!waiting()}
                onPress={() => void copy()}
                testID="push-telegram-copy"
              />
            </>
          }
        >
          <Button
            block
            label={t("cloudNotifyTelegramRetry")}
            busy={edits.busy("start")}
            disabled={host.data.readonly()}
            onPress={() => {
              copied.set(false);
              void start();
            }}
            testID="push-telegram-retry"
          />
        </If>
      }
      testID="push-telegram"
    >
      <OfflineNotice />
      <If when={edits.error("start")}>{(error) => <Banner tone="error" title={t("appPushTelegramFailed")} message={error()} />}</If>
      <If when={edits.error("open")}>{(error) => <Banner tone="error" title={t("appPushTelegramOpenFailed")} message={error()} />}</If>
      <If when={expired()}>
        <Banner tone="warning" title={t("cloudNotifyTelegramExpired")} />
      </If>
      {/* 断线时不在查询，不能一直转圈。 */}
      <If when={!expired() && edits.error("start") === null && !host.data.readonly()}>
        <View class="flex-row items-center gap-3">
          <Spinner size={20} tone="muted" accessibilityLabel={null} />
          <Text tone="muted" class="shrink">
            {t(waiting() ? "cloudNotifyTelegramWaiting" : "appPushTelegramStarting")}
          </Text>
        </View>
      </If>
    </Sheet>
  );
}
