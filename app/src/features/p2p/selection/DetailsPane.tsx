// 名称与保存位置：在当前主机上选文件夹，或改用最近用过的。
import type { JSX } from "nsh";
import { computed, Scroll, View } from "nsh";
import { LOCAL_HOST_ID } from "../../../bridge";
import { t } from "../../../i18n";
import { readSaveDirHistory, SAVE_DIR_HISTORY_ENABLED_PREF, SAVE_DIR_HISTORY_PREF, saveDirChoices } from "../../../shared/files";
import { folderName, FolderSheet, useFolderPicker } from "../../../shell";
import { agentField, hosts, session } from "../../../store";
import { Card, Field, Row, Section } from "../../../ui";

export interface DetailsPaneProps {
  name: string;
  /** 清空名称时沿用的名称。 */
  namePlaceholder: string;
  onName: (name: string) => void;
  saveDir: string;
  onSaveDir: (path: string) => void;
}

export function DetailsPane(props: DetailsPaneProps): JSX.Element {
  const folder = useFolderPicker({ value: () => props.saveDir, onPick: (path) => props.onSaveDir(path) });
  const recent = computed(() => {
    const values = agentField("preferences")?.values;
    if (values === undefined || values[SAVE_DIR_HISTORY_ENABLED_PREF] === false) return [];
    return saveDirChoices([], readSaveDirHistory(values[SAVE_DIR_HISTORY_PREF]), props.saveDir);
  });

  return (
    <>
      <Scroll class="min-h-0 flex-1" keyboardDismissMode="interactive" keyboardShouldPersistTaps="handled">
        <View class="gap-6 px-4 pb-6 pt-1">
          <Field
            label={t("btFileColumnName")}
            value={props.name}
            onChange={(value) => props.onName(value)}
            placeholder={props.namePlaceholder}
            hint={t("appBtNameHint")}
            kind="url"
            clearable
            testID="bt-name"
          />
          <Card>
            <Row
              title={session.hostId() === LOCAL_HOST_ID ? t("saveDir") : t("appBtSaveDirOn", { host: hosts.name(session.hostId()) })}
              description={folderName(props.saveDir) || t("selectSaveDir")}
              icon="folder"
              error={folder.error()}
              busy={folder.busy()}
              onPress={folder.open}
              testID="bt-save-dir"
            />
          </Card>
          <If when={recent().length > 0}>
            <Section title={t("saveDirRecent")}>
              <Each of={recent()} key={(path) => path}>
                {(path, index) => (
                  <Row title={folderName(path())} accessory="none" separator={index() > 0} onPress={() => folder.use(path())} />
                )}
              </Each>
            </Section>
          </If>
        </View>
      </Scroll>
      <FolderSheet picker={folder} />
    </>
  );
}
