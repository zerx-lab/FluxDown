// 标签页面板：切换、关闭、新建；无痕标签页单独一组。
import type { JSX } from "nsh";
import { untracked } from "nsh";
import { t } from "../../i18n";
import { confirm } from "../../shell";
import { animateNextUpdate } from "../../theme";
import { Button, IconButton, Row, Section, Sheet } from "../../ui";
import { siteOf } from "./address";
import { clearsOnExit } from "./library";
import { activeTab, type BrowserTab, closeAllTabs, closeTab, openTab, showTab, tabs } from "./tabs";
import { browserFeatures } from "./webview";

export interface TabsSheetProps {
  open: boolean;
  onClose: () => void;
}

export function TabsSheet(props: TabsSheetProps): JSX.Element {
  const normal = () => tabs().filter((tab) => !tab.incognito);
  const incognito = () => tabs().filter((tab) => tab.incognito);
  const show = (id: string) => {
    showTab(id);
    props.onClose();
  };
  const add = (hidden: boolean) => {
    openTab(null, { incognito: hidden });
    props.onClose();
  };
  const close = (id: string) => {
    // 最后一个关掉后回到新标签页，面板没有可选的了。
    if (untracked(tabs).length === 1) props.onClose();
    else animateNextUpdate();
    closeTab(id);
  };
  const closeAll = async () => {
    const choice = await confirm({
      title: t("appWebCloseAllTitle"),
      message: untracked(clearsOnExit) ? t("appWebCloseAllClears") : undefined,
      actions: [{ id: "close", label: t("appWebCloseAll"), destructive: true }],
    });
    if (choice === null) return;
    props.onClose();
    closeAllTabs();
  };
  return (
    <Sheet
      open={props.open}
      onClose={() => props.onClose()}
      title={t("appWebTabs")}
      trailing={[{ id: "tabs-close-all", icon: "trash-2", label: t("appWebCloseAll"), onPress: () => void closeAll() }]}
      footer={
        <>
          <Button block icon="plus" label={t("appWebAddTab")} onPress={() => add(false)} testID="tabs-new" />
          <If when={browserFeatures()?.incognito}>
            <Button
              block
              variant="secondary"
              icon="hat-glasses"
              label={t("appWebAddIncognito")}
              onPress={() => add(true)}
              testID="tabs-new-incognito"
            />
          </If>
        </>
      }
      testID="tabs-sheet"
    >
      <If when={normal().length > 0}>
        <TabGroup tabs={normal()} onShow={show} onClose={close} />
      </If>
      <If when={incognito().length > 0}>
        <TabGroup title={t("appWebIncognitoTab")} tabs={incognito()} onShow={show} onClose={close} />
      </If>
    </Sheet>
  );
}

function titleOf(tab: BrowserTab): string {
  if (tab.url === null) return tab.incognito ? t("appWebIncognitoTab") : t("appWebNewTab");
  return tab.title || siteOf(tab.url) || tab.url;
}

interface TabGroupProps {
  title?: string;
  tabs: readonly BrowserTab[];
  onShow: (id: string) => void;
  onClose: (id: string) => void;
}

function TabGroup(props: TabGroupProps): JSX.Element {
  return (
    <Section title={props.title}>
      <Each of={props.tabs} key={(tab) => tab.id}>
        {(tab) => {
          const { id } = untracked(tab);
          const label = () => t("appWebCloseTab", { title: titleOf(tab()) });
          return (
            <Row
              icon={tab().incognito ? "hat-glasses" : "globe"}
              title={titleOf(tab())}
              titleLines={1}
              description={siteOf(tab().url ?? "") || undefined}
              selected={activeTab()?.id === id}
              accessory="none"
              onPress={() => props.onShow(id)}
              actions={[{ label: label(), onTrigger: () => props.onClose(id) }]}
              control={<IconButton icon="x" tone="muted" label={label()} onPress={() => props.onClose(id)} />}
              testID="tab-row"
            />
          );
        }}
      </Each>
    </Section>
  );
}
