// 手动把一个 IP 或网段加进名单。
import type { JSX } from "nsh";
import { signal, untracked, View } from "nsh";
import { Haptics } from "nsh/mobile";
import { t } from "../../../i18n";
import { BT_GUARD_ENTRY_ACTIONS, type BtGuardEntryAction } from "../../../shared/protocol";
import { durationSecs, GUARD_DURATION_IDS, type GuardDurationId, parseCidr } from "../../../shared/settings";
import { reasonOf, type SheetControl, type Sheets, usePageHost, useUnsaved } from "../../../shell";
import { Banner, Button, Card, Field, Row, SelectSheet, Sheet } from "../../../ui";
import { useSaver } from "../../settings/host/saver";
import { enumText } from "../task/guard";
import { entriesChanged } from "./GuardBansPage";

export function AddEntrySheet(props: { params: Sheets["guardAddEntry"]; sheet: SheetControl }): JSX.Element {
  const host = usePageHost();
  const address = signal("");
  const action = signal<BtGuardEntryAction>("ban");
  const duration = signal<GuardDurationId>("forever");
  const reason = signal("");
  const touched = signal(false);
  const busy = signal(false);
  const failure = signal<string | null>(null);
  const choosing = signal<"action" | "duration" | null>(null);
  const saver = useSaver(() => props.sheet.open);
  useUnsaved(() => !busy() && (address().trim() !== "" || reason().trim() !== ""), () => t("btGuardAddTitle"));
  const problem = () => {
    const check = parseCidr(address());
    if (check.ok) return null;
    return check.issue === "empty" ? t("btGuardErrCidrEmpty") : t("btGuardErrCidrInvalid");
  };
  const durationLabel = (id: GuardDurationId) => (id === "forever" ? t("btGuardDurationForever") : enumText("btGuardDuration", id));

  const submit = async () => {
    touched.set(true);
    const check = parseCidr(untracked(address));
    if (!check.ok || untracked(busy)) return;
    busy.set(true);
    failure.set(null);
    try {
      const secs = durationSecs(untracked(duration));
      await host.rpc.daemon.bt.guard.entries.add({
        cidr: check.cidr,
        action: untracked(action),
        ...(secs === undefined ? {} : { durationSecs: secs }),
        reason: untracked(reason).trim(),
      });
      Haptics.notification("success");
      entriesChanged.update((n) => n + 1);
      props.sheet.onClose();
    } catch (error) {
      const why = reasonOf(error, host.name());
      failure.set(why);
      saver.tellIfGone(t("btGuardAddTitle"), why);
      Haptics.notification("error");
    } finally {
      busy.set(false);
    }
  };

  return (
    <Sheet
      {...props.sheet}
      title={t("btGuardAddTitle")}
      description={t("appGuardScope", { host: host.name() })}
      footer={
        <Button block label={t("btGuardAddConfirm")} busy={busy()} disabled={host.data.readonly()} onPress={() => void submit()} testID="guard-add-save" />
      }
      testID="guard-add-sheet"
    >
      <View class="gap-4">
        <If when={failure()}>{(text) => <Banner tone="error" title={t("btGuardAddFailed")} message={text()} />}</If>
        <Field
          label={t("btGuardAddCidr")}
          value={address()}
          onChange={(value) => address.set(value)}
          kind="code"
          placeholder={t("btGuardAddCidrPlaceholder")}
          error={touched() ? problem() : null}
          onBlur={() => touched.set(address() !== "")}
          testID="guard-add-address"
        />
        <Card>
          <Row title={t("btGuardAddAction")} value={enumText("btGuardAction", action())} accessory="menu" onPress={() => choosing.set("action")} testID="guard-add-action" />
          <Row title={t("btGuardAddDuration")} value={durationLabel(duration())} accessory="menu" onPress={() => choosing.set("duration")} testID="guard-add-duration" />
        </Card>
        <Field label={t("btGuardAddReason")} value={reason()} onChange={(value) => reason.set(value)} testID="guard-add-reason" />
      </View>
      <SelectSheet
        open={choosing() === "action"}
        onClose={() => choosing.set(null)}
        title={t("btGuardAddAction")}
        options={BT_GUARD_ENTRY_ACTIONS.map((key) => ({ key, label: enumText("btGuardAction", key) }))}
        selected={action()}
        onSelect={(key) => action.set(key)}
      />
      <SelectSheet
        open={choosing() === "duration"}
        onClose={() => choosing.set(null)}
        title={t("btGuardAddDuration")}
        options={GUARD_DURATION_IDS.map((key) => ({ key, label: durationLabel(key) }))}
        selected={duration()}
        onSelect={(key) => duration.set(key)}
      />
    </Sheet>
  );
}
