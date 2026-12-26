// 改一项停止做种的条件：跟随全局、不限制，或自己定一个数。
import type { JSX } from "nsh";
import { signal, untracked, View } from "nsh";
import { type MessageKey, t } from "../../../i18n";
import { loadSeedLimit, type SeedLimitKind, seedLimitToSend, type SeedMode } from "../../../shared/downloads";
import { type SheetControl, type Sheets, usePageHost, useUnsaved } from "../../../shell";
import { Banner, Button, NumberField, Segmented, Sheet } from "../../../ui";
import { submit } from "../../task/edit";
import { useSaving } from "../../task/editing";
import { saveSeedLimit, type SeedLimitId, seedLimitsOf } from "./seedLimits";

export const SEED_LIMITS = {
  ratioLimitMilli: { kind: "ratio", label: "btSeedRatioLimit" },
  postRatioLimitMilli: { kind: "ratio", label: "btSeedPostRatioLimit" },
  seedTimeLimitMinutes: { kind: "minutes", label: "btSeedTimeLimit" },
  inactiveTimeLimitMinutes: { kind: "minutes", label: "btSeedInactiveTimeLimit" },
} as const satisfies Record<SeedLimitId, { kind: SeedLimitKind; label: MessageKey }>;

export function SeedLimitSheet(props: { params: Sheets["btSeedLimit"]; sheet: SheetControl }): JSX.Element {
  const host = usePageHost();
  const { taskId, limit } = untracked(() => props.params);
  const { kind, label } = SEED_LIMITS[limit];
  /** 打开时的值；编辑期间不被推送覆盖。 */
  const opened = untracked(() => seedLimitsOf(host.hostId, taskId, host.data.peekTask(taskId))[limit]);
  const initial = loadSeedLimit(kind, opened);
  const mode = signal<SeedMode>(initial.mode);
  const number = signal<number | null>(Number(initial.text));
  /** 要提交的值，没有改动时就是 `opened`；数值不合法时为 null。 */
  const next = () => {
    const value = number();
    // 数值没动过时沿用原来的文字，才认得出没有改动。
    const text = value === null ? "" : value === Number(initial.text) ? initial.text : String(value);
    return seedLimitToSend(kind, { mode: mode(), text }, initial, opened);
  };
  const saving = useSaving({ taskId: () => taskId, what: "appPeerSeedStopWhen", open: () => props.sheet.open });
  useUnsaved(
    () => !saving.busy() && next() !== opened,
    () => t("appPeerSeedStopWhen"),
  );

  const save = async () => {
    const value = untracked(next);
    if (value === null) return;
    const send = () => submit(host, () => saveSeedLimit(host, taskId, limit, value));
    if (value === opened || (await saving.run(send))) props.sheet.onClose();
  };

  return (
    <Sheet
      {...props.sheet}
      title={t(label)}
      testID="seed-limit"
      footer={
        <Button
          block
          label={t("taskEditSave")}
          busy={saving.busy()}
          disabled={next() === null || host.data.readonly()}
          onPress={() => void save()}
          testID="seed-limit-save"
        />
      }
    >
      <View class="gap-4">
        <If when={saving.failure()}>{(failure) => <Banner tone="error" title={failure().reason} />}</If>
        <Segmented<SeedMode>
          options={[
            { key: "global", label: t("appPeerLimitGlobal") },
            { key: "unlimited", label: t("btSeedLimitsModeUnlimited") },
            { key: "custom", label: t("btSeedLimitsModeCustom") },
          ]}
          selected={mode()}
          onSelect={(key) => mode.set(key)}
          accessibilityLabel={t(label)}
        />
        <If when={mode() === "custom"}>
          <NumberField
            label={`${t(label)} (${t(kind === "ratio" ? "btSeedRatioUnit" : "timeUnitMinutes")})`}
            decimals={kind === "ratio" ? 2 : 0}
            value={number()}
            onChange={(value) => number.set(value)}
            error={next() === null ? t("appPeerLimitInvalid") : null}
            testID="seed-limit-value"
          />
        </If>
      </View>
    </Sheet>
  );
}
