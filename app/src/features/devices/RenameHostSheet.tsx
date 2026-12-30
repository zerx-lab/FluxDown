// 给主机改名：只改这部手机上显示的名称。
import type { JSX } from "nsh";
import { signal, untracked } from "nsh";
import { t } from "../../i18n";
import { reasonOf, type SheetControl, type Sheets, useUnsaved } from "../../shell";
import { hosts } from "../../store";
import { Button, Field, Sheet } from "../../ui";

const MAX = 64;

export function RenameHostSheet(props: { params: Sheets["renameHost"]; sheet: SheetControl }): JSX.Element {
  const { hostId } = untracked(() => props.params);
  const stored = untracked(() => hosts.name(hostId));
  const name = signal(stored);
  const failure = signal<string | null>(null);
  const saving = signal(false);
  const valid = () => name().trim() !== "";
  useUnsaved(
    () => !saving() && name().trim() !== stored,
    () => t("linkedDeviceRename"),
  );

  const save = async () => {
    if (!untracked(valid) || untracked(saving)) return;
    saving.set(true);
    try {
      await hosts.update({ id: hostId, name: untracked(name).trim() });
      props.sheet.onClose();
    } catch (error) {
      failure.set(reasonOf(error));
    } finally {
      saving.set(false);
    }
  };

  return (
    <Sheet
      {...props.sheet}
      title={t("linkedDeviceRename")}
      footer={<Button block label={t("queueSaveAction")} busy={saving()} disabled={!valid()} onPress={() => void save()} testID="host-rename-save" />}
      testID="host-rename-sheet"
    >
      <Field
        label={t("taskInfoColumnName")}
        value={name()}
        onChange={(value) => {
          name.set(value);
          failure.set(null);
        }}
        hint={t("appHostRenameHint")}
        error={failure()}
        maxLength={MAX}
        clearable
        autoFocus
        returnKey="done"
        onSubmit={() => void save()}
        testID="host-rename-name"
      />
    </Sheet>
  );
}
