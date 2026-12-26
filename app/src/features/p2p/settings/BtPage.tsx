// BitTorrent：总开关、新任务的默认值与做种；停止条件、端口、Tracker、I2P 与防吸血在子页。结构与电脑端相同。
import type { JSX } from "nsh";
import { t } from "../../../i18n";
import { confirm, type PageHost, usePageHost } from "../../../shell";
import { Section } from "../../../ui";
import { SubpageRow } from "../../settings/PageRow";
import { ChoiceSetting, enumOptions, HostSettingsPage, NumberSetting, ToggleSetting } from "../../settings/services/rows";
import { durationUnits, suffix } from "./units";

export function BtPage(): JSX.Element {
  const host = usePageHost();
  return (
    <HostSettingsPage title={t("setPageBt")}>
      <Section>
        <ToggleSetting name="bt_enabled" title={t("setBtEnabled")} />
      </Section>
      <If when={host.settings.flag("bt_enabled")}>
        <NewTaskSection />
        <SeedingSection />
        <Section title={t("setSecConnection")}>
          <SubpageRow page="btPort" />
          <SubpageRow page="btPeers" />
          <SubpageRow page="btI2p" />
        </Section>
        <Section title={t("setSecGuard")}>
          <SubpageRow page="btGuard" description={t("setSubBtGuardDesc")} />
          <SubpageRow page="btBans" />
          <SubpageRow page="btEvents" />
        </Section>
      </If>
    </HostSettingsPage>
  );
}

function NewTaskSection(): JSX.Element {
  return (
    <Section title={t("setSecBtDownload")}>
      <ChoiceSetting name="bt_piece_order" title={t("setBtPieceOrder")} options={enumOptions("bt_piece_order", "btPieceOrder")} />
      <ToggleSetting name="bt_first_last_pieces_first" title={t("setBtFirstLastPiecesFirstDefault")} description={t("setBtFirstLastPiecesFirstDefaultDesc")} />
      <ToggleSetting name="bt_selection_auto_default" title={t("setBtSelectionAutoDefault")} />
    </Section>
  );
}

function SeedingSection(): JSX.Element {
  const host = usePageHost();
  return (
    <Section title={t("setSecSeeding")}>
      <ToggleSetting name="bt_seed_enabled" title={t("setBtSeedEnabled")} description={t("setBtSeedEnabledDesc")} />
      <If when={host.settings.flag("bt_seed_enabled")}>
        <ToggleSetting name="bt_auto_reseed" title={t("setBtAutoReseed")} />
        <NumberSetting name="bt_seed_max_active" title={t("setBtSeedMaxActive")} description={t("setBtSeedMaxActiveDesc")} zero={t("setValueUnlimited")} />
        <SubpageRow page="btStop" />
      </If>
    </Section>
  );
}

const THEN_ACTIONS = () => [
  { key: "stop", label: t("btSeedStopSeeding") },
  { key: "delete", label: t("btSeedDeleteTask") },
  { key: "delete_files", label: t("btSeedDeleteTaskAndFiles") },
];

/** 之后每个达到条件的任务都会自动删，先说清后果。 */
async function approveThen(host: PageHost, next: string): Promise<boolean> {
  if (next === "stop") return true;
  const withFiles = next === "delete_files";
  const answer = await confirm({
    title: t(withFiles ? "appBtSeedDeleteFilesTitle" : "appBtSeedDeleteTitle"),
    message: t(withFiles ? "appBtSeedDeleteFilesMessage" : "appBtSeedDeleteMessage", { host: host.name() }),
    actions: [{ id: "use", label: t("appBtSeedDeleteUse"), destructive: true }],
  });
  return answer !== null;
}

export function BtStopPage(): JSX.Element {
  const host = usePageHost();
  const none = () => t("setValueUnlimited");
  return (
    <HostSettingsPage title={t("setSubBtStop")}>
      <Section footer={t("appBtSeedHint")}>
        <ChoiceSetting
          name="bt_seed_limit_operator"
          title={t("setBtSeedConditionsOperator")}
          options={[
            { key: "or", label: t("btSeedOperatorOr") },
            { key: "and", label: t("btSeedOperatorAnd") },
          ]}
        />
        <NumberSetting name="bt_seed_ratio_limit" title={t("setBtSeedRatioLimit")} zero={none()} units={suffix(t("btSeedRatioUnit"), 2)} />
        <NumberSetting name="bt_seed_post_ratio_limit" title={t("setBtSeedPostRatioLimit")} zero={none()} units={suffix(t("btSeedRatioUnit"), 2)} />
        <NumberSetting name="bt_seed_time_limit_minutes" title={t("setBtSeedTimeLimit")} zero={none()} units={durationUnits()} />
        <NumberSetting name="bt_seed_inactive_time_limit_minutes" title={t("setBtSeedInactiveTimeLimit")} zero={none()} units={durationUnits()} />
        <ChoiceSetting name="bt_seed_then_action" title={t("setBtSeedThenAction")} options={THEN_ACTIONS()} approve={(next) => approveThen(host, next)} />
      </Section>
    </HostSettingsPage>
  );
}
