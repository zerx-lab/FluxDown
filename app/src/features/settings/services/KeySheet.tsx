// 更换访问密钥：自己填或随机生成。主机确认换好之前，旧密钥一直有效，面板也这样写。
import type { JSX } from "nsh";
import { cleanup, signal, untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import { native } from "../../../bridge";
import { t } from "../../../i18n";
import { ACCESS_KEY_MAX_LEN, ACCESS_KEY_MIN_LEN, type AccessKeyIssue, validateAccessKey } from "../../../shared/settings";
import { confirm, reasonOf, type SheetControl, type Sheets, toast } from "../../../shell";
import { hosts } from "../../../store";
import { Banner, type BannerProps, Button, Field, Sheet, Text } from "../../../ui";
import { type ChangeResult, changeKey, copySecret, newKey, saveKeyHere } from "./gateway";

const ISSUES: Record<AccessKeyIssue, () => string> = {
  badChars: () => t("webKeyBadChars"),
  tooShort: () => t("webKeyTooShort", { min: ACCESS_KEY_MIN_LEN }),
  tooLong: () => t("webKeyTooLong", { max: ACCESS_KEY_MAX_LEN }),
  needsMix: () => t("webKeyNeedsMix"),
};

/** 打开后一直属于 `params.hostId`；请求期间不能关闭，新密钥只在这里有。 */
export function KeySheet(props: { params: Sheets["apiKey"]; sheet: SheetControl }): JSX.Element {
  const { hostId } = untracked(() => props.params);
  const name = untracked(() => hosts.name(hostId));
  const paired = untracked(() => hosts.get(hostId)?.linkFingerprint != null);
  let left = false;
  cleanup(() => {
    left = true;
  });
  const draft = signal(newKey());
  const issue = signal<AccessKeyIssue | null>(null);
  const saving = signal(false);
  const result = signal<ChangeResult | null>(null);
  // 面板开着时提示条不显示，复制的结果写在面板里。
  const copied = signal(false);
  const copyFailure = signal<string | null>(null);
  const done = () => result()?.kind === "changed";
  const halfway = () => result()?.kind === "unsaved";
  /** 主机可能已经只认这个密钥，不能再改成别的。 */
  const fixed = () => done() || halfway() || result()?.kind === "unknown";

  const edit = (value: string) => {
    draft.set(value);
    issue.set(null);
    result.set(null);
    copied.set(false);
    copyFailure.set(null);
  };
  const copy = async (key: string) => {
    if (left) {
      await copySecret(key);
      return;
    }
    copyFailure.set(null);
    try {
      await native.clipboard.write({ text: key, sensitive: true });
      Haptics.selection();
      copied.set(true);
    } catch (error) {
      copyFailure.set(reasonOf(error));
    }
  };
  const submit = async () => {
    if (untracked(saving)) return;
    const key = untracked(draft).trim();
    const problem = validateAccessKey(key);
    issue.set(problem);
    if (problem !== null) return;
    saving.set(true);
    const outcome = await (untracked(halfway) ? saveKeyHere(hostId, key) : changeKey(hostId, key, untracked(result)?.kind === "unknown"));
    result.set(outcome);
    saving.set(false);
    Haptics.notification(outcome.kind === "changed" ? "success" : "error");
    if (outcome.kind === "unsaved" || outcome.kind === "unknown") await offerCopy(outcome, key);
    else if (left) toast.show(outcome.kind === "changed" ? { text: `${name}: ${t("appApiKeyChanged")}` } : { tone: "error", text: `${name}: ${t(outcome.kind === "kept" ? "appApiKeyKept" : "appApiKeyRefused")}\n${outcome.reason}` });
  };
  /** 主机可能只认新密钥了，而手机没有存下：离开之前给出拿走它的机会。 */
  const offerCopy = async ({ kind, reason }: { kind: "unsaved" | "unknown"; reason: string }, key: string) => {
    const answer = await confirm({
      title: `${name}: ${t(kind === "unsaved" ? "appApiKeyUnsaved" : "appApiKeyUnknown")}`,
      message: `${reason}\n${t(kind === "unsaved" ? "appApiKeyUnsavedHint" : "appApiKeyUnknownHint")}`,
      actions: [{ id: "copy", label: t("appApiKeyCopyNew") }],
    });
    if (answer !== null) await copy(key);
  };

  const banner = (): BannerProps | null => {
    const outcome = result();
    switch (outcome?.kind) {
      case "changed":
        return { tone: "success", title: t("appApiKeyChanged"), message: t(paired ? "appApiKeyChangedPaired" : "appApiKeyChangedHere") };
      case "kept":
        return { tone: "error", title: t("appApiKeyKept"), message: outcome.reason };
      case "refused":
        return { tone: "error", title: t("appApiKeyRefused"), message: outcome.reason };
      case "unsaved":
        return { tone: "error", title: t("appApiKeyUnsaved"), message: `${outcome.reason}\n${t("appApiKeyUnsavedHint")}` };
      case "unknown":
        return { tone: "warning", title: t("appApiKeyUnknown"), message: t("appApiKeyUnknownHint") };
      default:
        return null;
    }
  };

  return (
    <Sheet
      {...props.sheet}
      dismissible={!saving()}
      title={t("appApiKeyChange")}
      description={t("appApiKeyChangeOn", { host: name })}
      footer={
        <If
          when={done()}
          else={
            <Button
              block
              label={t(halfway() ? "appApiKeySaveHere" : "appApiKeyChange")}
              busy={saving()}
              disabled={draft().trim() === ""}
              onPress={() => void submit()}
              testID="api-key-submit"
            />
          }
        >
          <Button block label={t("mobileViewDone")} onPress={props.sheet.onClose} testID="api-key-done" />
        </If>
      }
      testID="api-key-sheet"
    >
      <If when={banner()}>{(shown) => <Banner {...shown()} />}</If>
      <Field
        label={t("appApiKeyNew")}
        value={draft()}
        onChange={edit}
        kind="code"
        secret
        hint={t("appApiKeyRule", { min: ACCESS_KEY_MIN_LEN })}
        error={issue() === null ? null : ISSUES[issue() as AccessKeyIssue]()}
        disabled={saving()}
        readOnly={fixed()}
        returnKey="done"
        onSubmit={() => void submit()}
        testID="api-key-draft"
      />
      <If when={!fixed()}>
        <Button variant="secondary" icon="shuffle" label={t("appApiKeyRandom")} disabled={saving()} onPress={() => edit(newKey())} testID="api-key-random" />
      </If>
      <If when={copyFailure()}>{(reason) => <Banner tone="error" title={t("appCopyFailed")} message={reason()} />}</If>
      <Button
        variant="secondary"
        icon={copied() ? "check" : "copy"}
        label={t(copied() ? "fileHashCopied" : "appApiKeyCopyNew")}
        onPress={() => void copy(untracked(draft).trim())}
        testID="api-key-copy-new"
      />
      <If when={result() === null}>
        <Text variant="meta" tone="muted">{t("appApiKeyChangeImpact")}</Text>
      </If>
    </Sheet>
  );
}
