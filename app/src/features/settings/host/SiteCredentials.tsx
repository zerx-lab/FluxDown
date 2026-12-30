// 已保存的网站账号（HTTP 认证）。列表只有站点与用户名；密码不显示，编辑时留空表示不改。
import type { JSX } from "nsh";
import { effect, signal, untracked } from "nsh";
import { t } from "../../../i18n";
import type { SiteAuthEntryDto } from "../../../shared/protocol";
import { confirm, reasonOf, router, type SheetControl, usePageHost } from "../../../shell";
import { animateNextUpdate } from "../../../theme/motion";
import { Banner, EmptyState, Field, Row, SearchField, Section, Skeleton } from "../../../ui";
import { HostSettingsPage } from "../services/rows";
import { EditorSheet } from "./EditorSheet";
import { useSaver } from "./saver";

/** 条目多到要翻找时才给搜索框。 */
const SEARCH_ABOVE = 8;

/** 面板保存或删除后让列表重新读取；主机不推送这份数据。 */
const version = signal(0);

export function SiteCredentialsPage(): JSX.Element {
  const host = usePageHost();
  const saver = useSaver();
  const { siteAuth } = host.rpc.daemon;
  const entries = signal<readonly SiteAuthEntryDto[] | null>(null);
  const error = signal<string | null>(null);
  const clearError = signal<string | null>(null);
  const query = signal("");
  let latest = 0;
  const load = async () => {
    latest += 1;
    const mine = latest;
    error.set(null);
    try {
      const list = await siteAuth.list();
      if (mine === latest) entries.set(list);
    } catch (reason) {
      if (mine === latest) error.set(reasonOf(reason, host.name()));
    }
  };
  effect(() => {
    version();
    // 重新连上后再读一次。
    if (!host.data.readonly()) untracked(() => void load());
  });

  const shown = () => {
    const wanted = query().trim().toLowerCase();
    return (entries() ?? []).filter(({ site, user }) => `${site}\n${user}`.toLowerCase().includes(wanted));
  };
  const clear = async () => {
    const choice = await confirm({
      title: t("appHostSetAuthClearTitle", { host: host.name() }),
      message: t("appHostSetAuthRemoveDesc"),
      actions: [{ id: "clear", label: t("settingsSiteAuthClearAll"), destructive: true }],
    });
    if (choice !== "clear") return;
    clearError.set(null);
    try {
      const rest = await siteAuth.clear();
      animateNextUpdate();
      entries.set(rest);
    } catch (reason) {
      clearError.set(reasonOf(reason, host.name()));
      saver.tellIfGone(t("settingsSiteAuthTitle"), reasonOf(reason, host.name()));
    }
  };
  const add = () => router.present({ name: "siteCredential" });

  return (
    <HostSettingsPage
      title={t("setSubSiteAuth")}
      actions={[
        { id: "site-auth-add", icon: "plus", label: t("settingsSiteAuthAdd"), disabled: host.data.readonly(), onPress: add },
        ...((entries()?.length ?? 0) > 0 && !host.data.readonly()
          ? [
              {
                id: "site-auth-more",
                icon: "ellipsis",
                label: t("moreActions"),
                menu: [{ id: "clear", label: t("settingsSiteAuthClearAll"), icon: "trash-2", destructive: true, onSelect: () => void clear() }],
              } as const,
            ]
          : []),
      ]}
    >
      <If when={(entries()?.length ?? 0) > SEARCH_ABOVE}>
        <SearchField value={query()} onChange={(value) => query.set(value)} placeholder={t("settingsSiteAuthSearchHint")} />
      </If>
      <If when={clearError()}>
        {(message) => <Banner tone="error" title={t("appHostSetAuthClearFailed")} message={message()} />}
      </If>
      <If when={error()}>
        {(message) => (
          <EmptyState
            icon="circle-alert"
            title={t("appHostSetLoadFailed")}
            message={message()}
            actions={[{ label: t("mobileRetry"), onPress: () => void load() }]}
          />
        )}
      </If>
      <If when={entries() === null && error() === null}>
        <Skeleton height={112} />
      </If>
      <If when={entries()?.length === 0 && error() === null}>
        <EmptyState
          icon="key-round"
          title={t("settingsSiteAuthEmpty")}
          message={t("appHostSetSiteAuthDesc")}
          actions={[{ label: t("settingsSiteAuthAdd"), onPress: add, disabled: host.data.readonly() }]}
        />
      </If>
      <If when={shown().length > 0}>
        <Section footer={t("appHostSetSiteAuthFooter")}>
          <Each of={shown()} key={(entry) => entry.site}>
            {(entry) => (
              <Row
                title={entry().site}
                description={entry().user}
                readOnly={host.data.readonly()}
                onPress={() => router.present({ name: "siteCredential", site: entry().site, user: entry().user })}
                testID={`site-auth-${entry().site}`}
              />
            )}
          </Each>
        </Section>
      </If>
      <If when={query() !== "" && shown().length === 0}>
        <EmptyState icon="search" title={t("settingsSiteAuthNoMatch")} />
      </If>
    </HostSettingsPage>
  );
}

export function SiteCredentialSheet(props: { params: { site?: string; user?: string }; sheet: SheetControl }): JSX.Element {
  const { siteAuth } = usePageHost().rpc.daemon;
  const { site: savedSite = "", user: savedUser = "" } = untracked(() => props.params);
  const editing = savedSite !== "";
  const site = signal(savedSite);
  const user = signal(savedUser);
  const password = signal("");
  const checked = signal(false);

  const save = async (): Promise<boolean> => {
    checked.set(true);
    const target = untracked(site).trim();
    const name = untracked(user).trim();
    let pass = untracked(password);
    if (target === "" || name === "" || (pass === "" && !editing)) return false;
    if (pass === "") pass = (await siteAuth.get({ site: savedSite }))?.pass ?? "";
    // 同一网站只存一条；由主机按它的归一化规则查，添加时撞上已有的先确认。
    const existing = editing ? null : await siteAuth.get({ site: target });
    if (existing !== null) {
      const choice = await confirm({
        title: t("appHostSetAuthReplaceTitle", { site: existing.site }),
        message: t("appHostSetAuthReplaceDesc", { user: existing.user }),
        actions: [{ id: "replace", label: t("appHostSetAuthReplace"), destructive: true }],
      });
      if (choice === null) return false;
    }
    await siteAuth.save({ site: target, user: name, pass });
    if (!editing) animateNextUpdate();
    version.update((count) => count + 1);
    return true;
  };
  const remove = async (): Promise<boolean> => {
    await siteAuth.delete({ site: savedSite });
    animateNextUpdate();
    version.update((count) => count + 1);
    return true;
  };
  const missing = (value: string) => (checked() && value.trim() === "" ? t("appHostSetRequired") : null);

  return (
    <EditorSheet
      sheet={props.sheet}
      title={t(editing ? "settingsSiteAuthEdit" : "settingsSiteAuthAdd")}
      dirty={site() !== savedSite || user() !== savedUser || password() !== ""}
      onSave={save}
      remove={
        editing
          ? {
              label: t("settingsSiteAuthDelete"),
              title: t("appHostSetAuthRemoveTitle", { site: savedSite }),
              message: t("appHostSetAuthRemoveDesc"),
              run: remove,
            }
          : undefined
      }
    >
      <Field
        label={t("settingsSiteAuthSite")}
        kind="url"
        placeholder={t("settingsSiteAuthSitePlaceholder")}
        value={site()}
        error={missing(site())}
        // 站点是这条凭据的标识，改了就是另一条。
        readOnly={editing}
        onChange={(value) => site.set(value)}
        returnKey="next"
        testID="site-auth-site"
      />
      <Field
        label={t("proxyUsername")}
        kind="code"
        autoComplete="off"
        value={user()}
        error={missing(user())}
        onChange={(value) => user.set(value)}
        returnKey="next"
        testID="site-auth-user"
      />
      <Field
        label={t("proxyPassword")}
        secret
        autoComplete="off"
        placeholder={editing ? t("appHostSetPasswordKeep") : undefined}
        value={password()}
        error={editing ? null : missing(password())}
        onChange={(value) => password.set(value)}
        returnKey="done"
        testID="site-auth-password"
      />
    </EditorSheet>
  );
}
