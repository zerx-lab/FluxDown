// 一行一条的清单（Tracker、服务器、订阅地址）：设置页显示条数，点开在独立页编辑。
import type { JSX } from "nsh";
import { signal, untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import { t } from "../../../i18n";
import { type ConfigListDeps, type ConfigListPatcher, createConfigListPatcher, daemonSyncKey, type ListFormat, listEntries, listToStored } from "../../../shared/settings";
import { HostTag, OfflineNotice, reasonOf, router, useClosePage, usePageHost, usePageState, useUnsaved } from "../../../shell";
import { Banner, Button, Page, Row, TextArea } from "../../../ui";
import { SettingItem } from "../../settings/app/focus";
import { useSaver } from "../../settings/host/saver";

interface ListSpec {
  format: ListFormat;
  title: () => string;
  description: () => string;
  placeholder: () => string;
}

const LISTS = {
  bt_custom_trackers: {
    format: "lines",
    title: () => t("setBtTrackerList"),
    description: () => t("setBtTrackerListDesc"),
    placeholder: () => t("btTrackerPlaceholder"),
  },
  bt_tracker_sub_urls: {
    format: "lines",
    title: () => t("setBtTrackerSubUrls"),
    description: () => t("setBtTrackerSubUrlsDesc"),
    placeholder: () => t("btTrackerSubPlaceholder"),
  },
  bt_guard_filter_urls: {
    format: "lines",
    title: () => t("setBtGuardFilterUrls"),
    description: () => t("setBtGuardFilterUrlsDesc"),
    placeholder: () => t("btGuardFilterUrlsPlaceholder"),
  },
  ed2k_server_list: {
    format: "comma",
    title: () => t("setEd2kServerList"),
    description: () => t("setEd2kServerListDesc"),
    placeholder: () => t("ed2kServerPlaceholder"),
  },
  ed2k_server_sub_urls: {
    format: "lines",
    title: () => t("setEd2kServerSubUrls"),
    description: () => t("setEd2kServerSubUrlsDesc"),
    placeholder: () => t("ed2kServerSubPlaceholder"),
  },
  ed2k_nodes_dat_url: {
    format: "lines",
    title: () => t("setEd2kNodesSubUrls"),
    description: () => t("setEd2kNodesSubUrlsDesc"),
    placeholder: () => t("ed2kNodesSubPlaceholder"),
  },
} satisfies Record<string, ListSpec>;

export type ListName = keyof typeof LISTS;

/** 每份清单一个写入器工厂；`settings.writer` 按工厂区分，所以要固定下来。 */
const WRITERS = new Map(
  Object.entries(LISTS).map(([name, { format }]) => [
    name,
    (deps: ConfigListDeps): ConfigListPatcher<string> =>
      createConfigListPatcher(deps, name, (raw) => listEntries(format as ListFormat, raw ?? ""), (list) => listToStored(format as ListFormat, list.join("\n")), daemonSyncKey(name)),
  ]),
);

/** 把打开之后的增删合到主机此刻的清单上，别处同时加的行留着；别处没改过时连次序也照用户写的。 */
export function mergeEntries(original: readonly string[], mine: readonly string[], latest: readonly string[]): string[] {
  if (latest.join("\n") === original.join("\n")) return [...mine];
  const removed = new Set(original.filter((entry) => !mine.includes(entry)));
  const added = mine.filter((entry) => !original.includes(entry) && !latest.includes(entry));
  return [...latest.filter((entry) => !removed.has(entry)), ...added];
}

export function ListSetting(props: { name: ListName }): JSX.Element {
  const host = usePageHost();
  const spec = (): ListSpec => LISTS[props.name];
  const count = () => listEntries(spec().format, host.settings.text(props.name)).length;
  return (
    <SettingItem id={props.name}>
      <Row
        title={spec().title()}
        description={spec().description()}
        value={count() === 0 ? t("appBtListEmpty") : t("appBtListCount", { n: count() })}
        onPress={() => router.push({ name: "p2pList", list: untracked(() => props.name) })}
        testID={`setting-${props.name}`}
      />
    </SettingItem>
  );
}

/** 写到一半的清单不能生效，所以按「保存」；离开前有改动先问。 */
export function ListPage(props: { params: { list: ListName } }): JSX.Element {
  const host = usePageHost();
  const name = untracked(() => props.params.list);
  const spec: ListSpec = LISTS[name];
  const shown = () => listEntries(spec.format, host.settings.text(name)).join("\n");
  const original = usePageState("original", () => untracked(shown));
  const draft = usePageState("draft", () => untracked(original));
  const saving = signal(false);
  const failure = signal<string | null>(null);
  const saver = useSaver();
  const entries = () => listEntries(spec.format, draft());
  const dirty = () => entries().join("\n") !== original();
  const closePage = useClosePage();
  useUnsaved(() => dirty() && !saving(), spec.title);

  const save = async () => {
    saving.set(true);
    failure.set(null);
    const before = listEntries(spec.format, untracked(original));
    const mine = untracked(entries);
    try {
      await host.settings.writer(WRITERS.get(name) as (deps: ConfigListDeps) => ConfigListPatcher<string>)((latest) => mergeEntries(before, mine, latest));
      Haptics.notification("success");
      closePage();
    } catch (error) {
      const reason = reasonOf(error, host.name());
      failure.set(reason);
      Haptics.notification("error");
      saver.tellIfGone(spec.title(), reason);
    } finally {
      saving.set(false);
    }
  };
  return (
    <Page
      title={spec.title()}
      variant="pushed"
      tag={<HostTag />}
      footer={
        <>
          <If when={failure()}>{(reason) => <Banner tone="error" title={t("appBtSaveFailed")} message={reason()} />}</If>
          <Button block label={t("webhookSaveEndpoint")} busy={saving()} disabled={host.data.readonly() || !dirty()} onPress={() => void save()} testID="p2p-list-save" />
        </>
      }
    >
      <OfflineNotice />
      <TextArea
        label={t("appBtListCount", { n: entries().length })}
        value={draft()}
        onChange={(value) => draft.set(value)}
        kind="code"
        rows={8}
        placeholder={spec.placeholder()}
        hint={spec.description()}
        disabled={saving()}
        testID="p2p-list-text"
      />
    </Page>
  );
}
