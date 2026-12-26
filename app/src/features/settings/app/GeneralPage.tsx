// 通用：语言与单位、启动、下载时常亮、删除任务时怎样做、隐私，以及手势说明。
import type { JSX } from "nsh";
import { signal } from "nsh";
import { t } from "../../../i18n";
import { confirm, router } from "../../../shell";
import { prefs } from "../../../store";
import { Page, Row, Section } from "../../../ui";
import { onThisPhone } from "../../downloads/actions/files";
import { statusBarShown, statusLabel } from "../../downloads/filters";
import { OPEN_STATUSES, type OpenStatus, openStatus } from "../../downloads/openStatus";
import { SubpageRow } from "../PageRow";
import { STATUS_FILTER } from "./AppearancePage";
import { SettingItem } from "./focus";
import { HostToggle, type ListOption, OptionList, PrefChoice } from "./rows";

export const SIZE_UNITS = "appearance.file_size_units";
export const SPEED_UNIT = "mobile.speed_unit";
export const DELETE_BEHAVIOR = "mobile.delete_behavior";
export const OPEN_STATUS = "ui.downloads.open_status";
export const KEEP_AWAKE = "download.keep_awake";
export const AUTO_RESUME = "auto_resume_on_start";
export const ANALYTICS = "analytics_enabled";

const BEHAVIORS = ["ask", "keepFiles", "deleteFiles"] as const;
type Behavior = (typeof BEHAVIORS)[number];

export function GeneralPage(): JSX.Element {
  return (
    <Page title={t("setPageGeneral")} variant="pushed">
      <Section>
        <SubpageRow page="language" />
      </Section>
      <PrefChoice
        name={SIZE_UNITS}
        title={t("setFileSizeUnits")}
        description={t("setFileSizeUnitsDesc")}
        options={[
          { key: "legacy", label: "KB, MB, GB" },
          { key: "iec", label: "KiB, MiB, GiB" },
        ]}
        selected={prefs.choice(SIZE_UNITS, ["legacy", "iec"], "legacy")}
      />
      <PrefChoice
        name={SPEED_UNIT}
        title={t("mobileSpeedUnit")}
        description={t("appSpeedUnitDetail")}
        options={[
          { key: "bytes", label: prefs.get(SIZE_UNITS, "legacy") === "iec" ? "MiB/s" : "MB/s" },
          { key: "bits", label: "Mbps" },
        ]}
        selected={prefs.choice(SPEED_UNIT, ["bytes", "bits"], "bytes")}
      />
      <Section title={t("setSecStartup")}>
        <HostToggle name={AUTO_RESUME} title={t("setAutoResumeOnStart")} />
      </Section>
      <FirstFilter />
      <KeepAwake />
      <DeleteBehavior />
      <Section title={t("setSecPrivacy")}>
        <HostToggle name={ANALYTICS} title={t("setAnalyticsEnabled")} description={t("setAnalyticsEnabledDesc")} />
      </Section>
      <Gestures />
    </Page>
  );
}

/** 单选列表的写入：先生效，存不进去时恢复并在选中项下说明。 */
function useSavedChoice(name: string): { error: () => string | null; save: (value: string) => Promise<void> } {
  const failed = signal(false);
  return {
    error: () => (failed() ? t("appSaveFailed") : null),
    save: async (value) => {
      failed.set(false);
      if (!(await prefs.save(name, value))) failed.set(true);
    },
  };
}

function DeleteBehavior(): JSX.Element {
  const saved = useSavedChoice(DELETE_BEHAVIOR);
  const options = (): ListOption<Behavior>[] => [
    { id: "ask", label: t("fileExistsAsk") },
    { id: "keepFiles", label: t("appHabitsDeleteKeep") },
    { id: "deleteFiles", label: t("appHabitsDeleteFiles"), detail: t("appHabitsDeleteFilesDetail") },
  ];
  const choose = async (behavior: Behavior) => {
    // 之后不再逐次确认，所以在这里说清一次后果。
    if (behavior === "deleteFiles") {
      const choice = await confirm({
        title: t("appHabitsDeleteConfirmTitle"),
        message: t("appHabitsDeleteConfirmMessage"),
        actions: [{ id: "on", label: t("appHabitsDeleteConfirm"), destructive: true }],
      });
      if (choice !== "on") return;
    }
    await saved.save(behavior);
  };
  return (
    <SettingItem id={DELETE_BEHAVIOR}>
      <OptionList
        title={t("appHabitsDelete")}
        options={options()}
        selected={prefs.choice(DELETE_BEHAVIOR, BEHAVIORS, "ask")}
        onSelect={(behavior) => void choose(behavior)}
        error={saved.error()}
        footer={t("appHabitsDeleteFooter")}
        testID="delete-behavior"
      />
    </SettingItem>
  );
}

function FirstFilter(): JSX.Element {
  const saved = useSavedChoice(OPEN_STATUS);
  const options = (): ListOption<OpenStatus>[] =>
    OPEN_STATUSES.map((status) => ({ id: status, label: statusLabel(status) }));
  return (
    <SettingItem id={OPEN_STATUS}>
      <If when={statusBarShown()} else={<FilterHidden />}>
        <OptionList
          title={t("appHabitsFilter")}
          options={options()}
          selected={openStatus()}
          onSelect={(status) => void saved.save(status)}
          error={saved.error()}
          footer={t("appHabitsFilterFooter")}
          testID="open-status"
        />
      </If>
    </SettingItem>
  );
}

/** 状态筛选隐藏后总是显示全部任务，选默认筛选没有意义。 */
function FilterHidden(): JSX.Element {
  return (
    <Section title={t("appHabitsFilter")}>
      <Row
        title={statusLabel("all")}
        description={t("appHabitsFilterHidden")}
        onPress={() => router.push({ name: "settings", page: "appearance", focus: STATUS_FILTER })}
        testID="open-status-hidden"
      />
    </Section>
  );
}

/** 常亮只在查看这部手机的下载时起作用；连着别的主机时，这个键管的是那台主机休不休眠。 */
function KeepAwake(): JSX.Element {
  return (
    <Section>
      <If
        when={onThisPhone()}
        else={
          <SettingItem id={KEEP_AWAKE}>
            <Row title={t("appHabitsAwake")} description={t("appHabitsAwakeElsewhere")} readOnly testID="keep-awake-elsewhere" />
          </SettingItem>
        }
      >
        <HostToggle name={KEEP_AWAKE} title={t("appHabitsAwake")} description={t("mobileGeneralKeepAwakeDesc")} />
      </If>
    </Section>
  );
}

function Gestures(): JSX.Element {
  return (
    <Section title={t("appHabitsGestures")} footer={t("appHabitsGesturesFooter")}>
      <Row title={t("appHabitsSwipeRight")} value={t("appHabitsSwipeRightDoes")} />
      <Row title={t("appHabitsSwipeLeft")} value={t("delete")} />
      <Row title={t("appHabitsLongPress")} value={t("appHabitsLongPressDoes")} />
    </Section>
  );
}
