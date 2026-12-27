// BT 与 eD2K 登记到公共设置页里的条目：上传限速，以及「按协议设置」代理里的几项。
import type { JSX } from "nsh";
import { t, translate } from "../../../i18n";
import { btProxyHint } from "../../../shared/settings";
import { usePageHost } from "../../../shell";
import { Section } from "../../../ui";
import { ProtocolProxy } from "../../settings/host/texts";
import { ChoiceSetting, enumOptions, NumberSetting, ToggleSetting } from "../../settings/services/rows";
import { speedUnits } from "./units";

export function UploadLimit(): JSX.Element {
  return (
    <NumberSetting
      name="upload_limit_bytes"
      title={t("setUploadLimit")}
      description={t("setUploadLimitDesc")}
      zero={t("setValueUnlimited")}
      units={speedUnits()}
    />
  );
}

export function ProtocolRows(): JSX.Element {
  return (
    <>
      <ProtocolProxy name="proxy_protocol_bt" title={t("setPageBt")} description={`${t("appBtProxyOwnHint")}\n${t("proxyProtocolBtUrlHint")}`} />
      <ProtocolProxy name="proxy_protocol_ed2k" title={t("setPageEd2k")} description={t("proxyProtocolEd2kUrlHint")} />
    </>
  );
}

export function BtProxySection(): JSX.Element {
  const host = usePageHost();
  const enabled = () => host.settings.flag("bt_proxy_enabled");
  const hint = () => {
    const key = btProxyHint(host.settings.text("bt_proxy_source"), host.settings.text("proxy_type"), host.settings.text("proxy_host"), host.settings.text("proxy_port"));
    return enabled() && key !== null ? translate(key) : undefined;
  };
  return (
    <Section title={t("setPageBt")} footer={hint()}>
      <ToggleSetting name="bt_proxy_enabled" title={t("setBtProxyEnabled")} description={t("setBtProxyEnabledDesc")} />
      <If when={enabled()}>
        <ChoiceSetting name="bt_proxy_source" title={t("setBtProxySource")} options={enumOptions("bt_proxy_source", "btProxySource")} />
        <ToggleSetting name="bt_proxy_peers" title={t("setBtProxyPeers")} description={t("setBtProxyPeersDesc")} />
      </If>
    </Section>
  );
}
