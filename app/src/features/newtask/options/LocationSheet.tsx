// 「保存位置」：主机上从默认、最近用过的和文件夹选择里选；设备上只能填路径。
import type { JSX } from "nsh";
import { signal, untracked } from "nsh";
import { t } from "../../../i18n";
import { checkRemoteSaveDir, pathExample, type RemoteTarget } from "../../../shared/links";
import { folderName, type FolderPicker, useUnsaved } from "../../../shell";
import { Button, Field, Row, Section, Sheet, SheetAsks } from "../../../ui";
import { recentDirs } from "../defaults";
import type { NewTaskForm } from "../form";
import { ChoiceRow } from "./ChoiceRow";

export function LocationSheet(props: { open: boolean; form: NewTaskForm; folder: FolderPicker; onClose: () => void }): JSX.Element {
  const place = () => props.form.place();
  const recent = () => {
    const data = props.open ? props.form.target.data() : null;
    return data === null ? [] : recentDirs(data, place().categoryId, place().saveDir);
  };
  let browse = false;
  const choose = (run: () => void) => {
    run();
    props.onClose();
  };
  return (
    <Sheet
      open={props.open}
      onClose={props.onClose}
      onExited={() => {
        // 等这一层退场再打开选择器，不叠三层。
        if (browse && !untracked(props.form.busy)) props.folder.open();
        browse = false;
      }}
      title={t("settingsGroupSaveLocation")}
      testID="location-sheet"
    >
      <Section>
        <ChoiceRow
          title={t("appNewDirDefault")}
          description={place().chosen ? undefined : folderName(place().saveDir)}
          selected={!place().chosen}
          readOnly={props.form.busy()}
          onSelect={() => choose(() => props.form.setPlace({ saveDir: null }))}
          testID="location-default"
        />
        <If when={place().chosen}>
          <ChoiceRow
            title={t("appNewDirChosen")}
            description={folderName(place().saveDir)}
            selected
            readOnly={props.form.busy()}
            onSelect={props.onClose}
          />
        </If>
        <Row
          title={t("appNewDirPick")}
          icon="folder"
          readOnly={props.form.busy()}
          onPress={() => {
            browse = true;
            props.onClose();
          }}
          testID="location-browse"
        />
      </Section>
      <If when={recent().length > 0}>
        <Section title={t("saveDirRecent")}>
          <Each of={recent()} key={(dir) => dir}>
            {(dir) => (
              <Row
                title={folderName(dir())}
                titleLines={3}
                accessory="none"
                readOnly={props.form.busy()}
                onPress={() => choose(() => props.folder.use(dir()))}
                testID="location-recent"
              />
            )}
          </Each>
        </Section>
      </If>
    </Sheet>
  );
}

export function RemoteDirSheet(props: { open: boolean; form: NewTaskForm; device: RemoteTarget | null; onClose: () => void }): JSX.Element {
  /** 正在填的路径，关上面板才清掉；null 是没有动过。 */
  const typed = signal<string | null>(null);
  const error = signal<string | null>(null);
  const dir = () => typed() ?? props.form.place().saveDir;
  const changed = () => typed() !== null && dir().trim() !== props.form.place().saveDir;
  const leave = useUnsaved(changed, () => t("settingsGroupSaveLocation"));
  const style = () => props.device?.pathStyle ?? null;
  const save = () => {
    if (checkRemoteSaveDir(untracked(dir), untracked(style)) !== "ok") {
      error.set(t("downloadToPathInvalid", { example: pathExample(untracked(style)) }));
      return;
    }
    props.form.setPlace({ saveDir: untracked(dir).trim() || null });
    props.onClose();
  };
  return (
    <SheetAsks.Provider value={changed}>
      <Sheet
        open={props.open}
        onClose={() => leave(props.onClose)}
        onExited={() => {
          typed.set(null);
          error.set(null);
        }}
        title={t("settingsGroupSaveLocation")}
        testID="remote-dir-sheet"
      >
        <Field
          label={t("saveDir")}
          kind="code"
          value={dir()}
          onChange={(value) => {
            typed.set(value);
            error.set(null);
          }}
          placeholder={props.device?.defaultSaveDir ?? pathExample(style())}
          hint={t("downloadToRemoteDirHint")}
          error={error()}
          disabled={props.form.busy()}
          clearable
          autoFocus
          returnKey="done"
          onSubmit={save}
          testID="remote-dir"
        />
        <Button block label={t("appNewDirUse")} disabled={props.form.busy()} onPress={save} testID="remote-dir-save" />
      </Sheet>
    </SheetAsks.Provider>
  );
}
