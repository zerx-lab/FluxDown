// 保存位置：默认目录与最近用过的目录；分类、按文件类型选设备与完成后复制在子页。本机另外说明存储卡的状态。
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
import { folderName, FolderSheet, useFolderPicker, usePageActive, usePageHost } from "../../../shell";
import { daemonField } from "../../../store";
import { animateNextUpdate } from "../../../theme/motion";
import { Banner, Button, Row, Section } from "../../../ui";
import { SettingItem } from "../app/focus";
import { SubpageRow } from "../PageRow";
import { ChoiceSetting, enumOptions, HostSettingsPage, ToggleSetting } from "../services/rows";
import { saveError } from "../services/text";
import { useSaver } from "./saver";

export function FilesPage(): JSX.Element {
  return (
    <HostSettingsPage title={t("setPageFiles")}>
      <DefaultFolder />
      <Section title={t("setSecDevices")}>
        <SubpageRow page="deviceRules" />
      </Section>
      <Section footer={t("appHostSetTempFiles")}>
        <ChoiceSetting
          name="file_exists_behavior"
          title={t("setFileExistsBehavior")}
          options={enumOptions("file_exists_behavior", "fileExists")}
        />
        <SubpageRow page="export" />
      </Section>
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
  const picker = useFolderPicker({ value: dir, onPick: (path) => void saver.set("default_save_dir", t("setDefaultSaveDir"), path) });
  const check = useLocalFolder(local, dir);
  const free = () => {
    if (!local) return daemonField("runtimeStats")?.diskFreeBytes ?? null;
    const state = check();
    return state === null || state === "gone" ? null : state.freeBytes;
  };
  const recording = () => settings.value(SAVE_DIR_HISTORY_ENABLED_PREF) !== false;
  const recent = () => readSaveDirHistory(settings.value(SAVE_DIR_HISTORY_PREF)).filter((path) => path !== dir());
  const forgetError = () => saveError(host, SAVE_DIR_HISTORY_PREF) ?? saveError(host, CATEGORY_SAVE_DIR_HISTORY_PREF);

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
        title={t("setSecFolders")}
        footer={free() === null ? undefined : t("appHostSetFree", { size: fmt.bytes(free() ?? 0) })}
      >
        <SettingItem id="default_save_dir">
          <Row
            title={t("setDefaultSaveDir")}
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
          title={t("setRememberLastSaveDir")}
        />
        <SettingItem id={SAVE_DIR_HISTORY_ENABLED_PREF}>
          <Row
            title={t("setSaveDirHistory")}
            toggle={{ checked: recording(), onChange: (on) => void saver.set(SAVE_DIR_HISTORY_ENABLED_PREF, t("setSaveDirHistory"), on) }}
            error={saveError(host, SAVE_DIR_HISTORY_ENABLED_PREF)}
            readOnly={host.data.readonly()}
            testID={`setting-${SAVE_DIR_HISTORY_ENABLED_PREF}`}
          />
        </SettingItem>
        <SubpageRow page="categories" description={t("setSubCategoriesDesc")} />
      </Section>
      <If when={recording() && (recent().length > 0 || forgetError() !== null)}>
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
          <If when={forgetError()}>{(message) => <Row title={t("appHostSetNotSaved")} error={message()} />}</If>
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
