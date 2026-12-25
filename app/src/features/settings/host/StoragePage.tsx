// 文件保存到哪里：默认目录、最近用过的目录、各分类的目录；本机另外说明存储卡的状态。
import type { JSX } from "nsh";
import { effect, signal } from "nsh";
import { BridgeError, type DirectoryCheck, launch, LOCAL_HOST_ID, native } from "../../../bridge";
import { fmt, t } from "../../../i18n";
import {
  CATEGORY_SAVE_DIR_HISTORY_PREF,
  readSaveDirHistory,
  SAVE_DIR_HISTORY_ENABLED_PREF,
  SAVE_DIR_HISTORY_PREF,
} from "../../../shared/files";
import { CUSTOM_CATEGORIES_PREF_KEY } from "../../../shared/protocol";
import { folderName, FolderRow, FolderSheet, useFolderPicker, usePageActive, usePageHost } from "../../../shell";
import { daemonField } from "../../../store";
import { animateNextUpdate } from "../../../theme/motion";
import { Banner, Button, Row, Section } from "../../../ui";
import { SettingItem } from "../app/focus";
import { HostSettingsPage, ToggleSetting } from "../services/rows";
import { saveError } from "../services/text";
import { categories, categoryName, useCategoryEdits } from "./categories";
import { useSaver } from "./saver";

export function StoragePage(): JSX.Element {
  return (
    <HostSettingsPage title={t("settingsGroupSaveLocation")}>
      <DefaultFolder />
      <CategoryFolders />
    </HostSettingsPage>
  );
}

/** `gone` = 目录所在的存储卡没有挂载。 */
type FolderState = DirectoryCheck | "gone";

function DefaultFolder(): JSX.Element {
  const host = usePageHost();
  const { settings } = host;
  const saver = useSaver();
  const local = host.hostId === LOCAL_HOST_ID;
  const dir = () => settings.text("default_save_dir");
  const picker = useFolderPicker({ value: dir, onPick: (path) => void saver.set("default_save_dir", t("defaultSaveDir"), path) });
  const check = useLocalFolder(local, dir);
  const free = () => {
    if (!local) return daemonField("runtimeStats")?.diskFreeBytes ?? null;
    const state = check();
    return state === null || state === "gone" ? null : state.freeBytes;
  };
  const recording = () => settings.value(SAVE_DIR_HISTORY_ENABLED_PREF) !== false;
  const recent = () => readSaveDirHistory(settings.value(SAVE_DIR_HISTORY_PREF)).filter((path) => path !== dir());

  const forget = async () => {
    animateNextUpdate();
    await Promise.all([
      saver.set(SAVE_DIR_HISTORY_PREF, t("saveDirRecent"), []),
      saver.set(CATEGORY_SAVE_DIR_HISTORY_PREF, t("saveDirRecent"), {}),
    ]);
  };

  return (
    <>
      <CardNotice state={check()} onChoose={picker.open} />
      <Section
        title={t("appHostSetNewDownloads")}
        footer={free() === null ? undefined : t("appHostSetFree", { size: fmt.bytes(free() ?? 0) })}
      >
        <SettingItem id="default_save_dir">
          <Row
            title={t("defaultSaveDir")}
            description={folderName(dir()) || t("selectSaveDir")}
            error={picker.error() ?? saveError(host, "default_save_dir")}
            busy={picker.busy()}
            readOnly={host.data.readonly()}
            onPress={picker.open}
            testID="setting-default_save_dir"
          />
        </SettingItem>
        <ToggleSetting
          name="download.remember_last_save_dir"
          title={t("rememberLastSaveDir")}
          description={t("rememberLastSaveDirDesc")}
        />
        <SettingItem id={SAVE_DIR_HISTORY_ENABLED_PREF}>
          <Row
            title={t("saveDirHistory")}
            description={t("appHostSetHistoryDesc")}
            toggle={{ checked: recording(), onChange: (on) => void saver.set(SAVE_DIR_HISTORY_ENABLED_PREF, t("saveDirHistory"), on) }}
            error={saveError(host, SAVE_DIR_HISTORY_ENABLED_PREF)}
            readOnly={host.data.readonly()}
            testID={`setting-${SAVE_DIR_HISTORY_ENABLED_PREF}`}
          />
        </SettingItem>
      </Section>
      <If when={recording() && recent().length > 0}>
        <Section
          title={t("saveDirRecent")}
          description={t("appHostSetRecentDesc")}
          action={
            <Button
              label={t("appHostSetForget")}
              variant="ghost"
              size="sm"
              disabled={host.data.readonly()}
              onPress={() => void forget()}
              testID="forget-save-dirs"
            />
          }
        >
          <Each of={recent()}>
            {(path) => (
              <Row
                title={folderName(path())}
                titleLines={2}
                icon="history"
                accessory="none"
                accessibilityHint={t("appHostSetRecentDesc")}
                readOnly={host.data.readonly()}
                onPress={() => picker.use(path())}
              />
            )}
          </Each>
        </Section>
      </If>
      <FolderSheet picker={picker} />
    </>
  );
}

/**
 * 本机目录的状态；其他主机、没有检查成功时为 null。外壳没有插拔存储卡的事件，每次回到这一页时重新检查。
 */
function useLocalFolder(local: boolean, dir: () => string): () => FolderState | null {
  const active = usePageActive();
  const check = signal<FolderState | null>(null);
  let latest = 0;
  effect(() => {
    const path = dir();
    const wanted = active() && local && path !== "";
    latest += 1;
    const mine = latest;
    if (!wanted) {
      if (!local) check.set(null);
      return;
    }
    native.files.checkDirectory({ path }).then(
      (result) => {
        if (mine === latest) check.set(result);
      },
      (error: unknown) => {
        // 卡没有挂载时外壳不返回结果，以 `unavailable` 失败。
        if (mine === latest) check.set(error instanceof BridgeError && error.code === "unavailable" ? "gone" : null);
      },
    );
  });
  return check;
}

/** 存储卡拔出时说明下载会失败，插着时说明速度受它限制。 */
function CardNotice(props: { state: FolderState | null; onChoose: () => void }): JSX.Element {
  const problem = () => {
    const { state } = props;
    if (state === null || launch.platform !== "android") return null;
    if (state === "gone") return "gone";
    if (state.writable) return state.removable ? "slow" : null;
    return state.needsAccess ? "access" : "blocked";
  };
  const actions = () => [{ label: t("appHostSetChooseFolder"), onPress: props.onChoose }];
  return (
    <>
      <If when={problem() === "gone"}>
        <Banner tone="error" title={t("appHostSetCardGone")} message={t("appHostSetCardGoneDesc")} actions={actions()} />
      </If>
      <If when={problem() === "blocked" || problem() === "access"}>
        <Banner
          tone="error"
          title={t("appHostSetFolderBlocked")}
          message={t(problem() === "access" ? "appFolderNeedsAccess" : "appFolderNotWritable")}
          actions={actions()}
        />
      </If>
      <If when={problem() === "slow"}>
        <Banner tone="info" title={t("appHostSetCardSlow")} message={t("appHostSetCardSlowDesc")} />
      </If>
    </>
  );
}

function CategoryFolders(): JSX.Element {
  const host = usePageHost();
  const { settings } = host;
  const { edit, generateDirs } = useCategoryEdits();
  const move = (id: string, saveDir: string) =>
    edit((all) => (all.some((entry) => entry.id === id) ? all.map((entry) => (entry.id === id ? { ...entry, saveDir } : entry)) : null));
  const list = () => categories(settings).filter((entry) => entry.builtinType !== "all");
  return (
    <SettingItem id="category_dirs">
      <Section
        title={t("appHostSetCategoryFolders")}
        description={t("appHostSetCategoryFoldersDesc")}
        action={
          <Button
            label={t("appHostSetAutoDirs")}
            variant="ghost"
            size="sm"
            disabled={host.data.readonly() || settings.text("default_save_dir") === ""}
            onPress={() => void generateDirs()}
            testID="auto-category-dirs"
          />
        }
      >
        <If when={saveError(host, CUSTOM_CATEGORIES_PREF_KEY)}>
          {(error) => <Row title={t("appHostSetCategoriesFailed")} error={error()} />}
        </If>
        <Each of={list()} key={(category) => category.id}>
          {(category) => (
            <FolderRow
              title={categoryName(category())}
              value={category().saveDir}
              inherit={t("appHostSetSameAsDefault")}
              readOnly={host.data.readonly()}
              onChange={(saveDir) => void move(category().id, saveDir)}
              testID={`category-dir-${category().id}`}
            />
          )}
        </Each>
      </Section>
    </SettingItem>
  );
}
