// 本页链接：列出网页（含内嵌框架）里的链接，按类型与文字筛选，多选下载（DESIGN §16.4）。
import type { JSX } from "nsh";
import { batch, computed, effect, List, safeArea, signal, untracked, View } from "nsh";
import { Haptics } from "nsh/mobile";
import { native } from "../../../bridge";
import { t } from "../../../i18n";
import { reasonOf, toast } from "../../../shell";
import { type BarAction, Button, Checkbox, Chip, EmptyState, isLargeText, SearchField, Sheet, Spinner, Text } from "../../../ui";
import { withoutLogin } from "../address";
import { describeLinks, filterLinks, LINK_KINDS, type LinkKind, type LinkRow, MAX_PICKED, pickLinks } from "./model";

export interface LinksSheetProps {
  open: boolean;
  /** 看哪个标签页的链接；没有标签页时为 null。 */
  tabId: string | null;
  onClose: () => void;
}

type Load = { step: "loading" } | { step: "ready"; rows: readonly LinkRow[] } | { step: "failed"; reason: string };

/** 左侧勾选区宽度。 */
const GUTTER = 56;
const NONE: readonly LinkRow[] = [];

export function LinksSheet(props: LinksSheetProps): JSX.Element {
  const state = signal<Load>({ step: "loading" });
  const picked = signal<ReadonlySet<string>>(new Set());
  const kind = signal<LinkKind | null>(null);
  const query = signal("");
  const busy = signal(false);
  const failure = signal<string | null>(null);
  /** 关掉面板或重新读取后，之前那一次的答复作废。 */
  let turn = 0;

  const rows = computed(() => {
    const now = state();
    return now.step === "ready" ? now.rows : NONE;
  });
  const shown = computed(() => filterLinks(rows(), kind(), query()));
  const counts = computed(() => {
    const found = new Map<LinkKind, number>();
    for (const row of rows()) found.set(row.kind, (found.get(row.kind) ?? 0) + 1);
    return found;
  });
  /** 当前筛出来的都勾上了，或已经到上限勾不进更多。 */
  const allPicked = computed(() => {
    const chosen = picked();
    const list = shown();
    return list.every((row) => chosen.has(row.url)) || (chosen.size >= MAX_PICKED && list.some((row) => chosen.has(row.url)));
  });

  const load = async (tabId: string) => {
    turn += 1;
    const now = turn;
    state.set({ step: "loading" });
    try {
      const { links } = await native.browser.links({ tabId });
      if (now === turn) state.set({ step: "ready", rows: describeLinks(links) });
    } catch (error) {
      if (now === turn) state.set({ step: "failed", reason: reasonOf(error) });
    }
  };
  effect(() => {
    if (!props.open) return;
    untracked(() => {
      if (props.tabId !== null) void load(props.tabId);
    });
  });

  const exited = () => {
    turn += 1;
    batch(() => {
      state.set({ step: "loading" });
      picked.set(new Set());
      kind.set(null);
      query.set("");
      failure.set(null);
    });
  };
  const pick = (urls: Iterable<string>, on: boolean) => {
    Haptics.selection();
    picked.set(pickLinks(untracked(picked), urls, on));
  };
  const pickAll = () =>
    untracked(() =>
      pick(
        shown().map((row) => row.url),
        !allPicked(),
      ),
    );
  const download = async (tabId: string) => {
    if (busy()) return;
    busy.set(true);
    failure.set(null);
    try {
      const chosen = picked();
      const items = rows().flatMap(({ url }) => (chosen.has(url) ? [{ url, fileName: null, size: null }] : []));
      await native.browser.download({ tabId, items });
      props.onClose();
    } catch (error) {
      void Haptics.notification("error");
      const text = reasonOf(error);
      // 用户没等结果就关掉了面板。
      if (props.open) failure.set(text);
      else toast.show({ tone: "error", text });
    } finally {
      busy.set(false);
    }
  };

  /** 大字号时文字按钮会把标题挤成一列，换成图标。 */
  const allButton = (): BarAction => ({
    id: "links-all",
    icon: isLargeText() ? "list-checks" : undefined,
    label: t(allPicked() ? "deselectAll" : "selectAll"),
    disabled: busy(),
    onPress: pickAll,
  });

  return (
    <Sheet
      open={props.open}
      onClose={props.onClose}
      onExited={exited}
      title={t("appWebLinks")}
      size="full"
      scroll={false}
      padded={false}
      trailing={shown().length > 0 ? [allButton()] : undefined}
      pinned={
        rows().length > 0 ? (
          <View class="gap-2">
            <SearchField value={query()} onChange={(value) => query.set(value)} placeholder={t("appWebLinksSearch")} testID="links-search" />
            <If when={counts().size > 1}>
              <View class="flex-row flex-wrap gap-2">
                <Chip
                  label={t("categoryAll")}
                  count={rows().length}
                  selected={kind() === null}
                  onPress={() => kind.set(null)}
                  testID="links-kind:all"
                />
                <Each of={LINK_KINDS.filter(([name]) => counts().has(name))} key={([name]) => name}>
                  {(entry) => (
                    <Chip
                      label={t(entry()[1])}
                      count={counts().get(entry()[0])}
                      selected={kind() === entry()[0]}
                      onPress={() => kind.set(entry()[0])}
                      testID={`links-kind:${entry()[0]}`}
                    />
                  )}
                </Each>
              </View>
            </If>
          </View>
        ) : undefined
      }
      footer={
        props.tabId !== null && rows().length > 0 ? (
          <>
            <If when={failure()}>
              {(text) => (
                <View accessibilityLiveRegion="polite">
                  <Text variant="meta" tone="destructive">
                    {text()}
                  </Text>
                </View>
              )}
            </If>
            <If when={picked().size >= MAX_PICKED}>
              <Text variant="meta" tone="muted">
                {t("appWebLinksLimit", { n: MAX_PICKED })}
              </Text>
            </If>
            <Button
              block
              label={picked().size > 0 ? t("appMediaDownload", { n: picked().size }) : t("appMediaPick")}
              busy={busy()}
              disabled={picked().size === 0}
              onPress={() => void untracked(() => download(props.tabId ?? ""))}
              testID="links-download"
            />
          </>
        ) : undefined
      }
      testID="links-sheet"
    >
      <If
        when={state().step === "ready"}
        else={
          <LoadState
            state={state()}
            onRetry={() => {
              if (props.tabId !== null) void load(props.tabId);
            }}
          />
        }
      >
        <List
          class="min-h-0 flex-1"
          each={shown()}
          keyExtractor={(row) => row.url}
          estimatedItemSize={64}
          keyboardShouldPersistTaps="handled"
          contentStyle={{ paddingBottom: rows().length > 0 ? 16 : safeArea().bottom + 16 }}
          empty={
            <EmptyState icon="list-checks" title={t(rows().length === 0 ? "appWebLinksNone" : "appWebLinksNoMatch")} />
          }
          testID="links-list"
        >
          {(row) => (
            <LinkItem
              row={row()}
              picked={picked().has(row().url)}
              disabled={busy()}
              onPick={(on) => pick([row().url], on)}
            />
          )}
        </List>
      </If>
    </Sheet>
  );
}

/** 读取中与读取失败。 */
function LoadState(props: { state: Load; onRetry: () => void }): JSX.Element {
  return (
    <If
      when={props.state.step === "failed" ? props.state.reason : null}
      else={
        <View class="items-center gap-3 py-12" accessibilityLiveRegion="polite" testID="links-loading">
          <Spinner />
          <Text tone="muted">{t("mobileLoading")}</Text>
        </View>
      }
    >
      {(reason) => (
        <EmptyState
          icon="triangle-alert"
          title={t("appWebLinksFailed")}
          message={reason()}
          actions={[{ label: t("mobileRetry"), onPress: () => props.onRetry() }]}
        />
      )}
    </If>
  );
}

/** 一条链接。单元格会换给别的链接用，行里不留状态。 */
function LinkItem(props: { row: LinkRow; picked: boolean; disabled: boolean; onPick: (on: boolean) => void }): JSX.Element {
  const address = () => withoutLogin(props.row.url);
  return (
    <View class="min-h-16 flex-row items-center">
      <View class="shrink-0 items-center" style={{ width: GUTTER }}>
        <Checkbox
          checked={props.picked}
          accessibilityLabel={`${props.row.title}, ${address()}`}
          disabled={props.disabled}
          onChange={(on) => props.onPick(on)}
          testID={`link-pick:${props.row.url}`}
        />
      </View>
      {/* 读屏用左侧的勾选框。 */}
      <View
        accessibilityElementsHidden
        focusable={false}
        onPress={props.disabled ? undefined : () => props.onPick(!props.picked)}
        class="min-h-16 min-w-0 flex-1 justify-center gap-0.5 rounded-control py-2 pr-4 transition-colors duration-120 ease-out active:bg-muted"
      >
        <Text lines={2}>{props.row.title}</Text>
        <Text variant="meta" tone="muted" lines={1} ellipsis="middle">
          {address()}
        </Text>
      </View>
    </View>
  );
}
