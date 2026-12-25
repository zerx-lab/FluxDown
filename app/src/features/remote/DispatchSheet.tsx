// 向一台设备下发新任务。逐条报告结果：送达的从输入里移走，没送达和不确定的留下。
import type { JSX } from "nsh";
import { computed, effect, signal, untracked, View } from "nsh";
import { t } from "../../i18n";
import { checkRemoteSaveDir, pathExample } from "../../shared/links";
import { PasteButton, type SheetControl, type Sheets, useUnsaved } from "../../shell";
import { Banner, Button, Field, Sheet, Text, TextArea } from "../../ui";
import { usePhone } from "../devices/phone";
import { offlineDispatch, phoneOffline } from "./commands";
import { failureText, findDevice } from "./device";
import { readLinks } from "./links";
import { deliver, deliveryOf, forgetDelivery, watchDelivery } from "./outbox";

export function DispatchSheet(props: { params: Sheets["dispatch"]; sheet: SheetControl }): JSX.Element {
  const phone = usePhone(() => props.sheet.open);
  const device = () => findDevice(phone.data(), props.params.target);
  const target = () => device()?.target ?? null;

  const key = untracked(() => props.params.target);
  const delivery = () => deliveryOf(key);
  const progress = () => delivery()?.progress ?? null;
  const sending = () => progress() !== null;
  // 上次没有送达的内容，或关掉面板后仍在发送的内容。
  const kept = untracked(delivery)?.draft;
  const text = signal(kept?.text ?? "");
  const name = signal(kept?.name ?? "");
  const saveDir = signal(kept?.saveDir ?? "");
  const checked = signal(false);

  effect(() => {
    if (!props.sheet.open) return undefined;
    const unwatch = watchDelivery(key);
    return () => {
      unwatch();
      // 关上时还在发送的继续，结果用提示条说明；没在发送的就是不要了。
      if (!untracked(sending)) forgetDelivery(key);
    };
  });
  let wasSending = untracked(sending);
  effect(() => {
    const now = delivery();
    const finished = wasSending && !sending();
    wasSending = sending();
    if (!finished) return;
    untracked(() => {
      if (now === undefined) {
        if (props.sheet.open) props.sheet.onClose();
        return;
      }
      checked.set(false);
      text.set(now.draft.text);
      name.set(now.draft.name);
    });
  });

  const entries = computed(() => readLinks(text()).entries);
  const single = () => entries().length === 1;
  const linkError = () => (checked() && entries().length === 0 ? t("newDownloadNoValidUrlGeneric") : null);
  const dirError = () =>
    checkRemoteSaveDir(saveDir(), target()?.pathStyle ?? null) === "ok"
      ? null
      : t("downloadToPathInvalid", { example: pathExample(target()?.pathStyle ?? null) });
  const blocked = (): string | null => {
    if (phone.data() === null) return null;
    const offline = phoneOffline(phone);
    if (offline !== null) return offline;
    if (device() === null || (device() !== undefined && target() === null)) return t("mobileDeviceGone");
    return offlineDispatch(target()) === "blocked" ? t("appRemoteOffline", { device: target()?.name ?? "" }) : null;
  };

  const paste = (clip: string) => text.update((value) => (value.trim() === "" ? clip : `${value.trimEnd()}\n${clip}`));

  const send = () => {
    checked.set(true);
    const to = untracked(target);
    if (to === null || untracked(sending) || untracked(entries).length === 0 || untracked(dirError) !== null) return;
    void deliver(key, to, { text: untracked(text), name: untracked(name), saveDir: untracked(saveDir) });
  };

  const title = () => t("mobileDispatchTitle", { device: device()?.name ?? "" });
  // 发送中可以直接关；还没发的内容先问一声。
  useUnsaved(() => !sending() && (text().trim() !== "" || saveDir().trim() !== ""), title);
  const label = () => {
    const current = progress();
    if (current !== null && current.total > 1) return t("mobileDispatchSending", { done: current.done, total: current.total });
    return entries().length > 1 ? t("appDispatchMany", { n: entries().length }) : t("mobileDispatchSend");
  };

  return (
    <Sheet
      {...props.sheet}
      title={title()}
      footer={
        <Button block label={label()} busy={sending()} disabled={target() === null || blocked() !== null} onPress={send} testID="dispatch-send" />
      }
      testID="dispatch-sheet"
    >
      <View class="gap-4">
        <If when={delivery()?.result}>{(shown) => <Banner tone={shown().tone} title={shown().title} message={shown().message} />}</If>
        <If when={sending()}>
          <Text variant="meta" tone="muted">
            {t("appDispatchKeepsGoing")}
          </Text>
        </If>
        <If when={blocked()}>{(reason) => <Banner tone="warning" title={reason()} />}</If>
        <If when={blocked() === null && offlineDispatch(target()) === "queued"}>
          <Banner tone="info" title={t("downloadToOfflineHint")} />
        </If>
        <If when={phone.error()}>
          {(error) => <Banner tone="error" title={failureText(error())} actions={[{ label: t("mobileRetry"), onPress: () => phone.retry() }]} />}
        </If>
        <TextArea
          label={t("downloadUrl")}
          kind="code"
          value={text()}
          onChange={(value) => {
            text.set(value);
            checked.set(false);
          }}
          placeholder={t("newDownloadUrlPlaceholder")}
          hint={t("mobileDispatchUrlsHint")}
          error={linkError()}
          disabled={sending()}
          autoFocus
          trailing={<PasteButton onPaste={paste} />}
          testID="dispatch-links"
        />
        <If when={single()}>
          <Field label={t("appDispatchName")} value={name()} onChange={name.set} placeholder={t("appDispatchNameAuto")} disabled={sending()} testID="dispatch-name" />
        </If>
        <Field
          label={t("saveDir")}
          kind="code"
          value={saveDir()}
          onChange={saveDir.set}
          placeholder={target()?.defaultSaveDir ?? pathExample(target()?.pathStyle ?? null)}
          hint={t("downloadToRemoteDirHint")}
          error={dirError()}
          disabled={sending()}
          testID="dispatch-dir"
        />
        <If when={target()?.linkFingerprint != null && target()?.linkOnline === true}>
          <Text variant="meta" tone="muted">
            {t("appDispatchByLink", { device: target()?.name ?? "" })}
          </Text>
        </If>
      </View>
    </Sheet>
  );
}
