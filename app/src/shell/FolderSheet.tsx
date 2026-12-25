// 逐级浏览一台主机的目录，底部按钮选定当前这一级。由 `useFolderPicker` 打开。
// 在这台手机（Android）上从「存储位置」进入各处；没有权限时就地请用户授权，也可以新建文件夹。
import type { JSX } from "nsh";
import { announce, batch, computed, effect, List, Scroll, signal, untracked, View } from "nsh";
import { LOCAL_HOST_ID, native, type StorageInfo } from "../bridge";
import { fmt, t } from "../i18n";
import { hosts } from "../store";
import { Banner, Button, Field, Row, Section, Sheet, Skeleton, Text } from "../ui";
import { type FolderLevel, loadLevel, TOP } from "./folderLevel";
import { folderName } from "./folderName";
import { asksAllFiles, type FolderPicker } from "./folderPicker";
import { reasonOf } from "./reasonOf";
import { appVisible } from "./visibility";

export interface FolderSheetProps {
  picker: FolderPicker;
}

const nameOf = (path: string): string => folderName(path) || t("mobileLocalFolderLocations");

export function FolderSheet(props: FolderSheetProps): JSX.Element {
  const level = signal<FolderLevel | null>(null);
  const failure = signal<{ path: string; error: unknown } | null>(null);
  /** 正在打开的目录；只接受最近一次的结果。 */
  const opening = signal<string | null>(null);
  /** 系统的授权页或询问开着。 */
  const asking = signal(false);
  /** 正在输入的新文件夹名；null 时在浏览。 */
  const naming = signal<string | null>(null);
  const namingError = signal<string | null>(null);
  const creating = signal(false);
  let request = 0;

  // 退场动画里仍是关闭前的那台主机。
  let last: string = LOCAL_HOST_ID;
  const hostId = computed(() => (last = props.picker.browsing()?.host.hostId ?? last));
  const onPhone = () => hostId() === LOCAL_HOST_ID;
  const hostName = () => hosts.name(hostId());

  const load = async (path: string) => {
    const target = untracked(props.picker.browsing);
    if (target === null) return;
    request += 1;
    const current = request;
    opening.set(path);
    failure.set(null);
    try {
      const found = await loadLevel(target.host, path);
      if (current !== request) return;
      // 行随目录整个换掉，读屏不会自己读出到了哪里。
      if (untracked(level) !== null) announce(nameOf(found.path));
      level.set(found);
    } catch (error) {
      if (current === request) failure.set({ path, error });
    } finally {
      if (current === request) opening.set(null);
    }
  };
  effect(() => {
    const target = props.picker.browsing();
    untracked(() => {
      // 关闭后还在路上的结果作废；内容留到退场动画结束。
      request += 1;
      opening.set(null);
      if (target === null) return;
      level.set(null);
      naming.set(null);
      void load(target.path);
    });
  });

  const grant = async (path: string) => {
    if (untracked(asking)) return;
    const current = request;
    asking.set(true);
    try {
      await native.permission.request({ name: "allFiles" });
      if (current === request) await load(path);
    } catch (error) {
      if (current === request) failure.set({ path, error });
    } finally {
      asking.set(false);
    }
  };
  // 也可能自己去系统设置里开了权限：每次回到应用都重新看。
  effect(() => {
    if (!appVisible()) return;
    untracked(() => {
      const current = level();
      if (current?.access === "needsAccess") void load(current.path);
    });
  });

  const close = () => props.picker.browsing.set(null);
  const choose = () => {
    const path = untracked(level)?.path;
    if (!path) return;
    // 一起生效：外面看不到「已经关上，还没开始确认」的一刻。
    batch(() => {
      close();
      props.picker.use(path);
    });
  };
  const startNaming = () =>
    batch(() => {
      naming.set("");
      namingError.set(null);
    });
  const create = async () => {
    const parent = untracked(level)?.path;
    const name = untracked(naming)?.trim();
    if (!parent || !name || untracked(creating)) return;
    const current = request;
    creating.set(true);
    try {
      const { path } = await native.files.createDirectory({ parent, name });
      if (current !== request) return;
      await load(path);
      naming.set(null);
    } catch (error) {
      if (current === request) namingError.set(reasonOf(error));
    } finally {
      creating.set(false);
    }
  };

  const levels = () => {
    const current = level();
    return current === null ? [] : [current];
  };
  /** 停在一个列得出内容的目录里。 */
  const inFolder = () => level()?.access === "ok" && level()?.storage === null;
  /** 这台手机不写主机名。第一级读出来之前先写要去哪里，标题不会跟着变高。 */
  const description = () => {
    const path = level()?.path;
    if (onPhone()) return nameOf(path ?? props.picker.browsing()?.path ?? TOP);
    return path === undefined ? hostName() : `${hostName()} · ${folderName(path)}`;
  };

  return (
    <Sheet
      open={props.picker.browsing() !== null}
      onClose={({ reason }) => {
        if (untracked(naming) !== null && reason === "back") naming.set(null);
        else close();
      }}
      title={t(naming() === null ? "webFsPickTitle" : "mobileLocalFolderNew")}
      description={description()}
      leading={naming() === null ? undefined : { id: "folder-back", icon: "arrow-left", label: t("back"), onPress: () => naming.set(null) }}
      trailing={
        naming() === null && onPhone() && inFolder()
          ? [{ id: "folder-new", icon: "folder-plus", label: t("mobileLocalFolderNew"), disabled: opening() !== null, onPress: startNaming }]
          : undefined
      }
      size="full"
      scroll={false}
      padded={false}
      footer={
        naming() === null ? (
          <Button block label={t("mobileRssUseFolder")} disabled={!inFolder() || opening() !== null} onPress={choose} testID="folder-choose" />
        ) : (
          <Button
            block
            label={t("mobileLocalFolderCreate")}
            disabled={!naming()?.trim()}
            busy={creating()}
            onPress={() => void create()}
            testID="folder-create"
          />
        )
      }
      testID="folder-sheet"
    >
      <View class="min-h-0 flex-1">
        <View class="min-h-0 flex-1" accessibilityElementsHidden={naming() !== null}>
          <If when={failure()}>
            {(failed) => (
              <View class="px-4 pb-3">
                <Banner
                  tone="error"
                  title={reasonOf(failed().error, hostName())}
                  message={folderName(failed().path)}
                  actions={[
                    { label: t("mobileRetry"), icon: "refresh-cw", onPress: () => void load(failed().path) },
                    ...(failed().path === TOP
                      ? []
                      : [{ label: t(onPhone() ? "mobileLocalFolderLocations" : "defaultSaveDir"), onPress: () => void load(TOP) }]),
                  ]}
                />
              </View>
            )}
          </If>
          <If when={level() === null && opening() !== null}>
            <Loading />
          </If>
          {/* 每一级是一份新的列表，从顶部开始。 */}
          <Each of={levels()} key={(item) => item.path}>
            {(item) => (
              <If
                when={item().storage}
                else={
                  <Folders
                    level={item()}
                    opening={opening()}
                    asking={asking()}
                    onOpen={(path) => void load(path)}
                    onGrant={() => void grant(item().path)}
                  />
                }
              >
                {(storage) => <Places storage={storage()} opening={opening()} onOpen={(path) => void load(path)} />}
              </If>
            )}
          </Each>
        </View>
        {/* 盖在列表上面，返回时滚动位置还在。 */}
        <If when={naming() !== null}>
          <View class="absolute inset-0 bg-raised px-4">
            <Field
              label={t("mobileLocalFolderNamePlaceholder")}
              value={naming() ?? ""}
              onChange={(value) =>
                batch(() => {
                  naming.set(value);
                  namingError.set(null);
                })
              }
              error={namingError()}
              autoFocus
              returnKey="done"
              onSubmit={() => void create()}
              testID="folder-name"
            />
          </View>
        </If>
      </View>
    </Sheet>
  );
}

interface PlacesProps {
  storage: StorageInfo;
  opening: string | null;
  onOpen: (path: string) => void;
}

/** 这台手机的「存储位置」：常用的两处，以及插着的每个存储。 */
function Places(props: PlacesProps): JSX.Element {
  return (
    // 从新建下载打开时，下面的输入框还有焦点；不写 `handled`，点一行只算收键盘。
    <Scroll class="min-h-0 flex-1" keyboardShouldPersistTaps="handled">
      <View class="gap-6 px-4 pb-6 pt-1">
        <Section title={t("mobileLocalFolderQuick")}>
          <If when={props.storage.publicDir}>
            {(dir) => (
              <Row
                title={t("mobileLocalFolderDownload")}
                icon="download"
                busy={props.opening === dir()}
                onPress={() => props.onOpen(dir())}
                testID="place-download"
              />
            )}
          </If>
          <Row
            title={t("mobileLocalFolderAppDir")}
            description={t("mobileLocalFolderAppDirDesc")}
            icon="folder"
            busy={props.opening === props.storage.defaultDir}
            onPress={() => props.onOpen(props.storage.defaultDir)}
            testID="place-app"
          />
        </Section>
        <Section title={t("mobileLocalFolderDevices")}>
          <Each of={props.storage.volumes} key={(volume) => volume.path}>
            {(volume) => (
              <Row
                title={volume().label}
                description={t("appHostSetFree", { size: fmt.bytes(volume().freeBytes) })}
                icon={volume().removable ? "hard-drive" : "smartphone"}
                busy={props.opening === volume().path}
                onPress={() => props.onOpen(volume().path)}
              />
            )}
          </Each>
        </Section>
      </View>
    </Scroll>
  );
}

interface FoldersProps {
  level: FolderLevel;
  opening: string | null;
  asking: boolean;
  onOpen: (path: string) => void;
  onGrant: () => void;
}

function Folders(props: FoldersProps): JSX.Element {
  return (
    <List
      class="min-h-0 flex-1"
      each={props.level.dirs}
      keyExtractor={(dir) => dir.path}
      estimatedItemSize={56}
      keyboardShouldPersistTaps="handled"
      header={
        <If when={props.level.parent !== null}>
          <Row
            title={t(props.level.parent === TOP ? "mobileLocalFolderLocations" : "webFsParent")}
            icon="arrow-up"
            accessory="none"
            separator={false}
            busy={props.opening === props.level.parent}
            onPress={() => props.onOpen(props.level.parent ?? TOP)}
            testID="folder-parent"
          />
        </If>
      }
      empty={
        <View class="p-4">
          <If
            when={props.level.access === "needsAccess"}
            else={
              <Text tone="muted">
                {t(
                  props.level.access === "denied"
                    ? "webFsDenied"
                    : props.level.access === "protected"
                      ? "mobileLocalFolderProtected"
                      : "webFsEmpty",
                )}
              </Text>
            }
          >
            <Banner
              tone="warning"
              title={t(asksAllFiles() ? "mobileAllFilesTitle" : "mobileStoragePermTitle")}
              message={t(asksAllFiles() ? "mobileAllFilesDescNative" : "mobileStoragePermDesc")}
              actions={[{ label: t("mobileGoGrant"), busy: props.asking, onPress: props.onGrant }]}
            />
          </If>
        </View>
      }
    >
      {(dir, index) => (
        <Row
          title={dir().name}
          icon="folder"
          separator={index() > 0 || props.level.parent !== null}
          busy={props.opening === dir().path}
          onPress={() => props.onOpen(dir().path)}
        />
      )}
    </List>
  );
}

function Loading(): JSX.Element {
  return (
    <View class="gap-6 p-4">
      <Skeleton width="50%" height={20} />
      <Skeleton width="35%" height={20} />
      <Skeleton width="45%" height={20} />
    </View>
  );
}
