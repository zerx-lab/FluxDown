// 市场条目的详情面板：说明、版本、权限、网站、更新内容，安装与更新在这里确认（DESIGN §17.3）。
// 更新只在有新增权限时换成确认步骤，只列新增的。
import type { JSX } from "nsh";
import { cleanup, computed, signal, untracked, View } from "nsh";
import { fmt, type MessageKey, t } from "../../../i18n";
import {
  hostsToConfirm,
  installedVersionYanked,
  marketAction,
  permissionKeys,
  permissionsToConfirm,
  replacesLocalPlugin,
  riskOf,
  safeHttpUrl,
  yankedLabelKey,
} from "../../../shared/plugins";
import type { MarketEntryDto, PluginDto } from "../../../shared/protocol";
import {
  OfflineNotice,
  openOutside,
  type PageHost,
  router,
  type SheetControl,
  type Sheets,
  toast,
  usePageActive,
  usePageHost,
} from "../../../shell";
import { Banner, Button, Checkbox, EmptyState, Row, Section, Sheet, Spinner, Text } from "../../../ui";
import { PermissionList, RiskBadge } from "../manage/permissions";
import { findPlugin } from "../manage/state";
import { MissingComponents } from "./Missing";
import { displayEntry, type HostMarket, marketOf, needsConsent } from "./store";

interface View_ {
  market: HostMarket;
  entry: MarketEntryDto;
  installed: PluginDto | undefined;
}

export function EntrySheet(props: { params: Sheets["marketPlugin"]; sheet: SheetControl }): JSX.Element {
  const host = usePageHost();
  const market = marketOf(host);
  market.follow(() => true);
  const { pluginId, private: exclusive, step: first } = untracked(() => props.params);
  const step = signal(first);
  /** 用户勾过「我已了解」的版本。 */
  const acknowledged = signal<string | null>(null);
  const entry = computed(() => (exclusive ? market.privateEntry(pluginId) : market.publicEntry(pluginId)));
  const installed = () => findPlugin(host.data, pluginId);
  const view = (): View_ | undefined => {
    const current = entry();
    return current === undefined ? undefined : { market, entry: current, installed: installed() };
  };
  const loading = () => (exclusive ? market.privates().loading : market.catalog().loading);

  const run = async () => {
    const current = untracked(entry);
    if (current === undefined) return;
    step.set("detail");
    // 装好且没有要说的话就收起；缺组件、与别的插件重叠时留着给用户看。
    if ((await market.install(current)) && untracked(() => market.outcome(pluginId)) === undefined) props.sheet.onClose();
  };
  const cancel = () => (first === "confirm" ? props.sheet.onClose() : step.set("detail"));

  return (
    <Sheet
      {...props.sheet}
      size="full"
      title={view() === undefined ? pluginId : displayEntry(view()!.entry).name}
      description={view() === undefined ? undefined : [view()!.entry.author, `v${view()!.entry.version}`].filter(Boolean).join(" · ")}
      testID="market-sheet"
      footer={
        <If when={view()}>
          {(shown) => (
            <Actions
              view={shown()}
              step={step()}
              acknowledged={acknowledged() === shown().entry.version}
              onRun={() => void run()}
              onConfirm={() => step.set("confirm")}
              onCancel={cancel}
            />
          )}
        </If>
      }
    >
      <OfflineNotice />
      <If
        when={view()}
        else={
          <If when={loading()} else={<EmptyState icon="package-open" title={t("pluginErrorNotInMarket")} />}>
            <View class="flex-row items-center justify-center gap-2 py-8">
              <Spinner tone="muted" />
              <Text tone="muted">{t("pluginCommonLoading")}</Text>
            </View>
          </If>
        }
      >
        {(shown) => (
          <If when={step() === "confirm"} else={<Detail view={shown()} leave={() => props.sheet.onClose()} />}>
            <Consent view={shown()} />
          </If>
        )}
      </If>
      {/* 放在内容末尾而不是操作区：iOS 的操作区没有底色，文字会与下面的内容叠在一起。 */}
      <If when={view()}>
        {(shown) => (
          <If when={needsAck(host, shown(), step())}>
            <Failure view={shown()} />
            <Checkbox
              checked={acknowledged() === shown().entry.version}
              onChange={(checked) => acknowledged.set(checked ? shown().entry.version : null)}
              label={t("pluginConsentAcknowledge")}
              disabled={shown().market.installing().has(shown().entry.pluginId)}
              testID="market-acknowledge"
            />
          </If>
        )}
      </If>
    </Sheet>
  );
}

/** 完全信任的插件要先勾「我已了解」，与电脑端相同；只更新且没有新增权限时不问。 */
function needsAck(host: PageHost, { entry, installed }: View_, step: "detail" | "confirm"): boolean {
  if (riskOf(entry.permissions) !== "full") return false;
  return step === "confirm" || marketAction(entry, installed, host.data.hello()?.serviceVersion ?? "") === "install";
}

/** 上次安装没成的原因。要勾选的面板写在勾选旁，其余写在开头。 */
function Failure(props: { view: View_ }): JSX.Element {
  return (
    <If when={props.view.market.failure(props.view.entry.pluginId)}>{(reason) => <Banner tone="error" title={reason()} />}</If>
  );
}

/** 固定在底部的动作：按本机状态给安装、更新或不能装的原因。 */
function Actions(props: {
  view: View_;
  step: "detail" | "confirm";
  acknowledged: boolean;
  onRun: () => void;
  onConfirm: () => void;
  onCancel: () => void;
}): JSX.Element {
  const host = usePageHost();
  const action = () => marketAction(props.view.entry, props.view.installed, host.data.hello()?.serviceVersion ?? "");
  const busy = () => props.view.market.installing().has(props.view.entry.pluginId);
  const readonly = () => host.data.readonly();
  const blocked = () => readonly() || (needsAck(host, props.view, props.step) && !props.acknowledged);
  const updating = () => props.view.installed !== undefined;
  const busyLabel = () => t(updating() ? "marketUpdatingButton" : "marketInstallingButton");
  const press = () => {
    if (action() === "update" && needsConsent(props.view.entry, props.view.installed)) props.onConfirm();
    else props.onRun();
  };
  const unavailable = () => {
    if (action() === "installed") return t("marketInstalledButton");
    if (action() === "needsAppUpdate") return t("marketNeedsAppUpdate", { version: props.view.entry.minAppVersion });
    return t("marketUnavailableButton");
  };

  return (
    <View class="gap-2 self-stretch">
      <If
        when={props.step === "confirm"}
        else={
          <If
            when={action() === "install" || action() === "update"}
            else={<Button label={unavailable()} variant="secondary" disabled block testID="market-blocked" />}
          >
            <Button
              label={busy() ? busyLabel() : t(updating() ? "marketUpdateButton" : "appPluginAuthorizeInstall")}
              busy={busy()}
              disabled={blocked()}
              block
              onPress={press}
              testID="market-primary"
            />
          </If>
        }
      >
        <View class="gap-2">
          <Button
            label={busy() ? busyLabel() : t(updating() ? "pluginPermConfirmUpdateOk" : "pluginPermConfirmInstallOk")}
            busy={busy()}
            disabled={blocked()}
            block
            onPress={props.onRun}
            testID="market-confirm"
          />
          <Button label={t("cancel")} variant="secondary" block onPress={props.onCancel} />
        </View>
      </If>
    </View>
  );
}

/** 只列这次新增的权限与网站。 */
function Consent(props: { view: View_ }): JSX.Element {
  const permissions = () => permissionsToConfirm(props.view.entry, props.view.installed);
  const sites = () => hostsToConfirm(props.view.entry, props.view.installed);
  const updating = () => props.view.installed !== undefined;
  return (
    <View class="gap-4 self-stretch" testID="market-consent">
      <Text>
        {t(updating() ? "pluginPermConfirmUpdateBody" : "pluginPermConfirmInstallBody", { version: props.view.entry.version })}
      </Text>
      <If when={replacesLocalPlugin(props.view.entry, props.view.installed)}>
        <Banner tone="warning" title={t("privatePluginReplaceWarning")} />
      </If>
      <If when={riskOf(props.view.entry.permissions) === "full"}>
        <Banner tone="warning" title={t("pluginConsentFullTrustWarning")} />
      </If>
      <PermissionList permissions={permissions()} hosts={sites()} pageScriptHosts={[]} onlyNew />
    </View>
  );
}

function Detail(props: { view: View_; leave: () => void }): JSX.Element {
  const host = usePageHost();
  const { market } = untracked(() => props.view);
  const entry = () => props.view.entry;
  const id = () => entry().pluginId;
  market.showsFailure(id, usePageActive());
  const openPlugin = () => {
    const identity = untracked(id);
    props.leave();
    router.push({ name: "plugin", identity });
  };
  const outcome = () => market.outcome(id());
  const update = () =>
    props.view.installed !== undefined &&
    marketAction(entry(), props.view.installed, host.data.hello()?.serviceVersion ?? "") === "update";
  const yanked = () => yankedLabelKey(entry().yanked);
  const installedYanked = () => {
    const installed = props.view.installed;
    if (installed === undefined) return null;
    const entries = installed.source === "private" ? market.privates().entries : market.catalog().entries;
    const label = yankedLabelKey(installedVersionYanked(entries, installed) ?? "");
    return label === null ? null : t("pluginInstalledVersionYanked", { label: t(label as MessageKey) });
  };
  const homepage = () => safeHttpUrl(entry().homepage);
  const published = () => {
    const at = Date.parse(entry().publishTime);
    return Number.isNaN(at) ? entry().publishTime : fmt.date(Math.floor(at / 1000));
  };

  return (
    <View class="gap-4 self-stretch">
      <If when={!needsAck(host, props.view, "detail")}>
        <Failure view={props.view} />
      </If>
      <If when={outcome()}>
        {(result) => (
          <>
            <MissingComponents names={result().missing} leave={props.leave} />
            <If when={result().notice}>
              {(notice) => <Banner tone="info" title={notice()} actions={[{ label: t("appPluginOpenPage"), onPress: openPlugin }]} />}
            </If>
          </>
        )}
      </If>
      <If when={installedYanked()}>{(warning) => <Banner tone="error" title={warning()} />}</If>
      <If when={yanked()}>{(label) => <Banner tone="warning" title={t(label() as MessageKey)} />}</If>
      <If when={displayEntry(entry()).description}>{(description) => <Text selectable>{description()}</Text>}</If>
      <RiskBadge risk={riskOf(entry().permissions)} />
      <If when={update()}>
        <Changes view={props.view} />
      </If>
      <PermissionList permissions={entry().permissions} hosts={entry().networkHosts ?? []} pageScriptHosts={[]} />
      <Section title={t("pluginDetailInfo")}>
        <Row title={t("pluginDetailIdentity")} description={id()} />
        <If when={entry().author}>
          <Row title={t("pluginDetailAuthor")} description={entry().author} />
        </If>
        <If when={entry().publishTime}>
          <Row title={t("pluginDetailPublishTime")} value={published()} />
        </If>
        <If when={entry().minAppVersion}>
          <Row title={t("pluginDetailMinAppVersion")} value={entry().minAppVersion} />
        </If>
        <If when={homepage()}>
          {(url) => (
            <Row
              title={t("pluginDetailHomepage")}
              description={url()}
              accessory="external"
              onPress={() => void openOutside(url())}
              testID="market-homepage"
            />
          )}
        </If>
      </Section>
      <If when={entry().channel !== "private"}>
        <Favorite market={market} pluginId={id()} />
      </If>
    </View>
  );
}

/** 更新相对装着的版本带来什么：版本，以及有没有新要的权限与网站。 */
function Changes(props: { view: View_ }): JSX.Element {
  const added = () => [
    ...permissionsToConfirm(props.view.entry, props.view.installed).map((permission) => {
      const keys = permissionKeys(permission);
      return keys === null ? permission : t(keys.name as MessageKey);
    }),
    ...hostsToConfirm(props.view.entry, props.view.installed),
  ];
  return (
    <Section title={t("appPluginChanges")} testID="market-changes">
      <Row title={t("appMaintenanceVersion")} value={`v${props.view.installed?.version ?? ""} → v${props.view.entry.version}`} />
      <Row
        title={
          added().length === 0
            ? t("appPluginNoNewAccess")
            : t("appPluginNewAccess", { names: added().join(t("pluginResolverConflictJoin")) })
        }
      />
    </Section>
  );
}

function Favorite(props: { market: HostMarket; pluginId: string }): JSX.Element {
  const host = usePageHost();
  const failed = signal(false);
  let gone = false;
  cleanup(() => {
    gone = true;
  });
  const toggle = async () => {
    failed.set(false);
    if (await props.market.toggleFavorite(untracked(() => props.pluginId))) return;
    // 面板已经关掉，这一行看不到了。
    if (gone) toast.show({ text: t("marketFavoriteFailed"), tone: "error" });
    else failed.set(true);
  };
  const usable = () => props.market.signedIn() && !props.market.favorites().failed;
  const count = () => props.market.favorites().counts[props.pluginId] ?? 0;
  const note = () => {
    if (!props.market.signedIn()) return t("marketFavoriteLoginRequired");
    if (props.market.favorites().failed) return t("marketFavoritesLoadFailed");
    return count() > 0 ? t("appPluginFavoriteCount", { count: count() }) : undefined;
  };
  return (
    <Section>
      <Row
        title={t("marketFavoriteAdd")}
        description={note()}
        toggle={{
          checked: props.market.favorites().mine.includes(props.pluginId),
          onChange: () => void toggle(),
        }}
        busy={props.market.favoriting().has(props.pluginId)}
        readOnly={!usable() || host.data.readonly()}
        error={failed() ? t("marketFavoriteFailed") : null}
        testID="market-favorite"
      />
    </Section>
  );
}