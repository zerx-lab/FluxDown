// 三个摘要行：下载到、保存位置、分类与队列。各写当前值，点开就地选。
import type { Accessor, JSX } from "nsh";
import { computed, effect, signal, View } from "nsh";
import { launch, LOCAL_HOST_ID, native } from "../../../bridge";
import { t, translate } from "../../../i18n";
import { categoryLabel } from "../../../shared/downloads";
import type { CategoryPickMode } from "../../../shared/files";
import { folderName, FolderSheet, useFolderPicker } from "../../../shell";
import { hosts } from "../../../store";
import { Row, Section, Sheet, Text } from "../../../ui";
import { byPosition } from "../../queues/model";
import { labelOf } from "../../queues/text";
import type { HostDefaults } from "../defaults";
import { destinationName, relayOf } from "../destinations";
import { type NewTaskForm, usedOptions } from "../form";
import { useLookup } from "../lookups";
import { ChoiceRow } from "./ChoiceRow";
import { DestinationSheet } from "./DestinationSheet";
import { LocationSheet, RemoteDirSheet } from "./LocationSheet";
import { optionNames } from "./model";

export function SummaryRows(props: { form: NewTaskForm }): JSX.Element {
  const open = signal<"destination" | "location" | "placement" | null>(null);
  const close = () => open.set(null);
  const folder = useFolderPicker({
    value: () => props.form.place().saveDir,
    onPick: (path) => props.form.setPlace({ saveDir: path }),
    host: () => props.form.target.session(),
    checking: props.form.checkingFolder,
  });

  // 逐级浏览的面板是共用的，没有停用的样子，提交时收起。
  effect(() => {
    if (props.form.busy()) folder.browsing.set(null);
  });

  const onHost = () => props.form.destination().kind === "host";
  /** 只发给一台设备时才能指定目录：各设备的路径写法不同。 */
  const device = () => {
    const destination = props.form.destination();
    return destination.kind === "devices" && destination.values.length === 1
      ? (props.form.devices().find((item) => item.value === destination.values[0]) ?? null)
      : null;
  };
  const onCard = useOnCard(props.form);
  const locationText = () => {
    const { saveDir } = props.form.place();
    if (saveDir !== "") return folderName(saveDir);
    return onHost() ? t("appNewDirUnknown") : folderName(device()?.defaultSaveDir ?? "") || t("appNewDirEach");
  };
  /** 发到设备时由谁发送、不会带上哪些选项。 */
  const deviceNote = () => {
    const relay = relayOf(props.form.destination(), props.form.devices());
    const names = optionNames(usedOptions(props.form));
    const sent = names === "" ? t("appNewSendToDevicesHint") : t("appNewDeviceIgnores", { names });
    return relay === null ? sent : `${t("appNewSentVia", { host: hosts.name(relay) })}\n${sent}`;
  };

  return (
    <>
      <Section>
        <Row
          title={t("downloadTo")}
          value={destinationName(props.form.destination(), props.form.devices())}
          description={onHost() ? undefined : deviceNote()}
          readOnly={props.form.busy()}
          accessory="menu"
          onPress={() => open.set("destination")}
          testID="new-destination"
        />
        <Row
          title={t("settingsGroupSaveLocation")}
          description={onCard() ? `${locationText()}\n${t("appHostSetCardSlowDesc")}` : locationText()}
          error={folder.error()}
          busy={folder.busy() || props.form.checkingFolder()}
          readOnly={props.form.busy() || (onHost() ? props.form.defaults() === null : device() === null)}
          accessory="menu"
          onPress={() => open.set("location")}
          testID="new-location"
        />
        <If when={props.form.defaults()}>
          {(defaults) => (
            <Row
              title={t("appNewPlacement")}
              value={placementText(props.form, defaults())}
              description={isStopped(props.form, defaults()) ? t("appNewQueueStopped") : undefined}
              // 换分类也是换目录，会被随后确认好的目录盖掉。
              readOnly={props.form.busy() || props.form.checkingFolder()}
              accessory="menu"
              onPress={() => open.set("placement")}
              testID="new-placement"
            />
          )}
        </If>
      </Section>
      <If when={onHost() && props.form.optionLimits().length > 0}>
        <View class="px-1">
          <Text variant="meta" tone="muted" testID="new-option-limits">
            {props.form.optionLimits().join("\n")}
          </Text>
        </View>
      </If>
      <DestinationSheet open={open() === "destination"} form={props.form} onClose={close} />
      <LocationSheet open={open() === "location" && onHost()} form={props.form} folder={folder} onClose={close} />
      <RemoteDirSheet open={open() === "location" && !onHost()} form={props.form} device={device()} onClose={close} />
      <PlacementSheet open={open() === "placement"} form={props.form} onClose={close} />
      <FolderSheet picker={folder} />
    </>
  );
}

/** 这次下载单独选的目录在能拔出的存储卡上。默认目录在卡上时设置里已经说过，这里不重复。 */
function useOnCard(form: NewTaskForm): Accessor<boolean> {
  const found = useLookup(
    () => {
      const destination = form.destination();
      const { chosen, saveDir } = form.place();
      const here = destination.kind === "host" && destination.hostId === LOCAL_HOST_ID;
      return launch.platform === "android" && here && chosen ? saveDir : null;
    },
    // 只比路径：检查目录会试写，目录不存在时还会建出来。
    async (dir: string) => {
      const { volumes } = await native.files.storage();
      return volumes.some(({ path, removable }) => removable && `${dir}/`.startsWith(`${path}/`));
    },
    0,
  );
  return computed<boolean>((before = false) => {
    const lookup = found();
    return lookup.state === "waiting" ? before : lookup.state === "done" && lookup.result;
  });
}

const queueOf = (form: NewTaskForm, defaults: HostDefaults) => defaults.queues.find((queue) => queue.queueId === form.place().queueId);

/** 队列停着时，任务要等它启动才会开始。 */
const isStopped = (form: NewTaskForm, defaults: HostDefaults): boolean => queueOf(form, defaults)?.isRunning === false;

function placementText(form: NewTaskForm, defaults: HostDefaults): string {
  const queue = queueOf(form, defaults);
  const parts = queue === undefined ? [] : [labelOf(queue)];
  if (defaults.categories.length > 0) parts.unshift(categoryText(form.place().category, defaults));
  return parts.join(" · ");
}

function categoryText(mode: CategoryPickMode, defaults: HostDefaults): string {
  if (mode.kind === "none") return t("saveDirCategoryNone");
  const category = mode.kind === "category" ? defaults.categories.find((item) => item.id === mode.id) : undefined;
  return category === undefined ? t("saveDirCategoryAuto") : categoryLabel(translate, category);
}

function PlacementSheet(props: { open: boolean; form: NewTaskForm; onClose: () => void }): JSX.Element {
  const categories = () => props.form.defaults()?.categories ?? [];
  const mode = () => props.form.place().category;
  // 换分类就是换目录，之前手动选的目录不再有效。
  const setCategory = (category: CategoryPickMode) => props.form.setPlace({ category, saveDir: null });
  return (
    <Sheet open={props.open} onClose={props.onClose} title={t("appNewPlacement")} testID="placement-sheet">
      <If when={categories().length > 0}>
        <Section title={t("saveDirCategory")}>
          <ChoiceRow
            title={t("saveDirCategoryAuto")}
            description={t("appNewCategoryAutoHint")}
            selected={mode().kind === "auto"}
            readOnly={props.form.busy()}
            onSelect={() => setCategory({ kind: "auto" })}
            testID="category-auto"
          />
          <ChoiceRow
            title={t("saveDirCategoryNone")}
            selected={mode().kind === "none"}
            readOnly={props.form.busy()}
            onSelect={() => setCategory({ kind: "none" })}
            testID="category-none"
          />
          <Each of={categories()} key={(category) => category.id}>
            {(category) => (
              <ChoiceRow
                title={categoryLabel(translate, category())}
                description={folderName(category().saveDir ?? "")}
                selected={isChosen(mode(), category().id)}
                readOnly={props.form.busy()}
                onSelect={() => setCategory({ kind: "category", id: category().id })}
                testID={`category-${category().id}`}
              />
            )}
          </Each>
        </Section>
      </If>
      <Section title={t("setShowSidebarQueues")}>
        <Each of={byPosition(props.form.defaults()?.queues ?? [])} key={(queue) => queue.queueId}>
          {(queue) => (
            <ChoiceRow
              title={labelOf(queue())}
              description={queue().isRunning ? undefined : t("appNewQueueStopped")}
              selected={props.form.place().queueId === queue().queueId}
              readOnly={props.form.busy()}
              onSelect={() => props.form.setPlace({ queueId: queue().queueId })}
              testID={`queue-${queue().queueId}`}
            />
          )}
        </Each>
      </Section>
    </Sheet>
  );
}

const isChosen = (mode: CategoryPickMode, id: string): boolean => mode.kind === "category" && mode.id === id;
