// 授权：插件要的全部能力与网站。完全信任的插件要先勾选「我已了解」。
import type { JSX } from "nsh";
import { effect, signal, untracked } from "nsh";
import { t } from "../../../i18n";
import { hasPendingConsent, riskOf } from "../../../shared/plugins";
import { type SheetControl, type Sheets, usePageHost } from "../../../shell";
import { Banner, Button, Checkbox, Sheet, Text } from "../../../ui";
import { grantConsent } from "./actions";
import { pluginFailureText } from "./errors";
import { PermissionList } from "./permissions";
import { findPlugin, pageScriptSites, pluginName } from "./state";

export function ConsentSheet(props: { params: Sheets["pluginConsent"]; sheet: SheetControl }): JSX.Element {
  const host = usePageHost();
  const identity = untracked(() => props.params.identity);
  const plugin = () => findPlugin(host.data, identity);
  // 打开时的那一份：授权或在别处卸载之后，退场动画里内容不变。
  const shown = signal(untracked(plugin));
  const pending = () => {
    const current = plugin();
    return current !== undefined && hasPendingConsent(current);
  };
  // 刚装好或更新后，插件列表的事件可能比安装的应答晚到：等到它要授权之后，才能凭「不用授权了」关闭。
  let asked = false;
  effect(() => {
    if (pending()) {
      asked = true;
      shown.set(plugin());
    } else if (asked && untracked(() => props.sheet.open)) props.sheet.onClose();
  });
  const full = () => riskOf(shown()?.permissions ?? []) === "full";
  /** 勾选只对当时列出的内容有效：别处更新了插件，就要重新看过。 */
  const agreedTo = signal<string | null>(null);
  const contents = () => {
    const current = shown();
    return JSON.stringify(current && [current.version, current.permissions, current.networkHosts, pageScriptSites(current)]);
  };
  const agreed = () => agreedTo() === contents();
  const busy = signal(false);
  const failure = signal<string | null>(null);

  const grant = async () => {
    const target = untracked(shown);
    if (target === undefined || untracked(busy)) return;
    busy.set(true);
    failure.set(null);
    try {
      await grantConsent(host, target);
    } catch (error) {
      failure.set(pluginFailureText(error, host.name()));
    } finally {
      busy.set(false);
    }
  };

  // 要勾选的面板一定滚到了末尾，失败原因写在勾选旁；其余写在开头。
  const Failure = () => (
    <If when={failure()}>{(reason) => <Banner tone="error" title={t("pluginConsentFailed", { message: reason() })} />}</If>
  );

  return (
    <Sheet
      {...props.sheet}
      title={t("pluginConsentTitle", { name: shown() === undefined ? identity : pluginName(shown()!) })}
      size="full"
      testID="plugin-consent"
      footer={
        <Button
          block
          label={t("pluginConsentGrant")}
          busy={busy()}
          disabled={host.data.readonly() || !pending() || (full() && !agreed())}
          onPress={() => void grant()}
          testID="plugin-consent-grant"
        />
      }
    >
      <Text variant="meta" tone="muted">
        {t("pluginConsentIntro")}
      </Text>
      <If when={host.data.readonly()}>
        <Text variant="meta" tone="muted">
          {t("appActionOffline")}
        </Text>
      </If>
      <If when={!full()}>
        <Failure />
      </If>
      <If when={shown()}>
        {(current) => (
          <PermissionList
            permissions={current().permissions}
            hosts={current().networkHosts}
            pageScriptHosts={pageScriptSites(current())}
          />
        )}
      </If>
      <Text variant="meta" tone="muted">
        {t("pluginConsentNativeNotAudited")}
      </Text>
      {/* 放在内容末尾而不是操作区：iOS 的操作区没有底色，文字会与下面的内容叠在一起。 */}
      <If when={full()}>
        <Failure />
        <Checkbox checked={agreed()} onChange={(next) => agreedTo.set(next ? untracked(contents) : null)} label={t("pluginConsentAcknowledge")} testID="plugin-consent-acknowledge" />
      </If>
    </Sheet>
  );
}
