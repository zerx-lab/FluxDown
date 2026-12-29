// 速度与连接：限速与线程数在主页面，CDN 与多网卡在「加速」子页。
import type { JSX } from "nsh";
import { t } from "../../../i18n";
import { byteUnit } from "../../../shared/files";
import { HIGH_SEGMENTS_WARN_ABOVE, SEVERE_SEGMENTS_WARN_ABOVE, THREAD_PRESETS, threadsRisk } from "../../../shared/links";
import { router, settingsParts, usePageHost } from "../../../shell";
import { type NumberUnit, Row, Section } from "../../../ui";
import { SubpageRow } from "../PageRow";
import { HostSettingsPage, NumberSetting, ToggleSetting } from "../services/rows";
import { hostHas } from "./hostKeys";
import { PresetNumber } from "./numbers";
import { usesProxy } from "./ProxyPage";

const speedUnits = (): NumberUnit[] => [
  { key: "mb", label: `${byteUnit(2)}/s`, factor: 1024 ** 2 },
  { key: "kb", label: `${byteUnit(1)}/s`, factor: 1024 },
];

export function SpeedPage(): JSX.Element {
  return (
    <HostSettingsPage title={t("setPageSpeed")}>
      <Section title={t("setSecLimits")}>
        <NumberSetting
          name="speed_limit_bytes"
          title={t("setSpeedLimit")}
          description={t("appHostSetSpeedDesc")}
          units={speedUnits()}
          zero={t("setValueUnlimited")}
        />
        <Each of={settingsParts("speed", "limits")}>
          {(part) => {
            const Part = part().component;
            return <Part />;
          }}
        </Each>
      </Section>
      <ConnectionSection />
      <Section>
        <SubpageRow page="boost" />
        <Row
          title={t("appHostSetSchedule")}
          description={t("appHostSetScheduleDesc")}
          onPress={() => router.push({ name: "queues" })}
          testID="open-queues"
        />
      </Section>
    </HostSettingsPage>
  );
}

/** 连接数太多时会被服务器限速或封禁，写明数字与后果。 */
function riskText(segments: number): string | undefined {
  switch (threadsRisk(segments)) {
    case "danger":
      return t("threadsRiskSevereDesc", { count: segments, limit: SEVERE_SEGMENTS_WARN_ABOVE });
    case "warning":
      return t("threadsRiskDesc", { count: segments, limit: HIGH_SEGMENTS_WARN_ABOVE });
    default:
      return undefined;
  }
}

function ConnectionSection(): JSX.Element {
  const { settings } = usePageHost();
  const segments = () => settings.number("default_segments");
  return (
    <Section title={t("setSecConnection")} footer={riskText(segments())}>
      <PresetNumber
        name="default_segments"
        title={t("setDefaultThreads")}
        description={t("appHostSetThreadsDesc")}
        presets={[
          { value: 0, label: t("auto"), detail: t("appHostSetThreadsAuto") },
          ...THREAD_PRESETS.map((value) => ({
            value,
            label: String(value),
            detail: value === 1 ? t("appHostSetThreadsSingle") : undefined,
          })),
        ]}
        customTitle={t("appHostSetThreadsCustom")}
      />
      <If when={segments() === 0}>
        <NumberSetting
          name="auto_max_connections"
          title={t("setAutoMaxConnections")}
          zero={t("setValueUnlimited")}
        />
      </If>
    </Section>
  );
}

export function BoostPage(): JSX.Element {
  const host = usePageHost();
  const { settings } = host;
  return (
    <HostSettingsPage title={t("setSubBoost")}>
      <Section>
        <If when={hostHas("cdn_crowd_enabled")}>
          <ToggleSetting name="cdn_crowd_enabled" title={t("setCdnCrowdEnabled")} description={t("setCdnCrowdEnabledDesc")} />
        </If>
        <ToggleSetting
          name="cdn_multi_enabled"
          title={t("setCdnMultiEnabled")}
          description={usesProxy(host) ? t("appHostSetCdnProxied") : t("setCdnMultiEnabledDesc")}
        />
        <If when={settings.flag("cdn_multi_enabled")}>
          <PresetNumber
            name="cdn_max_nodes"
            title={t("setCdnMaxNodes")}
            presets={[{ value: 0, label: t("auto") }, ...[2, 4, 8].map((value) => ({ value, label: String(value) }))]}
            customTitle={t("appHostSetCdnNodes")}
          />
        </If>
        <If when={hostHas("multi_nic_enabled")}>
          <ToggleSetting name="multi_nic_enabled" title={t("setMultiNicEnabled")} description={t("setMultiNicEnabledDesc")} />
        </If>
      </Section>
    </HostSettingsPage>
  );
}
