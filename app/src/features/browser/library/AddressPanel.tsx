// 输入页：盖住网页，输入网址或搜索。第一行写明回车会做什么，随输入筛选书签与历史。
import type { InputRef, JSX, Signal } from "nsh";
import { computed, createMotion, keyboardFrame, List, safeArea, signal, untracked, View } from "nsh";
import { isCancelled, native } from "../../../bridge";
import { t } from "../../../i18n";
import { reasonOf } from "../../../shell";
import { Field, Icon, IconButton, type IconName, PAGE_COLUMN, PAGE_MARGIN, SectionHeader, Text } from "../../../ui";
import { duration } from "../../../theme/tokens";
import { excerpt } from "../../search/model";
import { ResultRow } from "../../search/ResultRow";
import { type Destination, destinationOf, ENGINES, shortUrl, siteOf, withoutLogin } from "../address";
import { browserFeatures } from "../webview";
import { searchEngine } from "./engine";
import { visits } from "./history";
import { bookmarks } from "./library";
import { idleSuggestions, pastedDestination, searchable, type Suggestion, typedSuggestions } from "./suggestions";

/** 输入页打开期间的内容。由主页面存进页面状态：窗口宽窄变化、页面重建后，没提交的输入还在。 */
export interface AddressInput {
  /** 打开时填好的网址，不含账号密码；新标签页为空。 */
  readonly start: string;
  readonly text: Signal<string>;
  /** 改过之后才按内容筛选。 */
  readonly edited: Signal<boolean>;
}

/** `current`：当前网页的地址，新标签页为 null。 */
export function addressInput(current: string | null): AddressInput {
  const start = current === null ? "" : withoutLogin(current);
  return { start, text: signal(start), edited: signal(false) };
}

export interface AddressPanelProps {
  input: AddressInput;
  /** 无痕标签页里不列出历史。 */
  incognito: boolean;
  /** 打开与下载之前都会先调 `onClose`。 */
  onVisit: (url: string) => void;
  /** 网页打不开、要交给新建下载的链接，如 `magnet:`。 */
  onDownload: (url: string) => void;
  onClose: () => void;
}

const as = <Kind extends Suggestion["kind"]>(row: Suggestion, kind: Kind) =>
  row.kind === kind ? (row as Extract<Suggestion, { kind: Kind }>) : undefined;

/** 铺满放它的容器；系统返回由主页面处理。 */
export function AddressPanel(props: AddressPanelProps): JSX.Element {
  const { start, text, edited } = untracked(() => props.input);
  const pasteNote = signal<string | null>(null);
  let field: InputRef | undefined;

  const to = computed(() => destinationOf(text(), searchEngine()));
  const query = () => (edited() ? searchable(text()) : "");
  const rows = computed<Suggestion[]>(() => {
    const visited = props.incognito ? [] : visits();
    const target = to();
    return edited() && target !== null
      ? typedSuggestions(target, text(), bookmarks(), visited)
      : idleSuggestions(target, start, bookmarks(), visited);
  });

  const go = (target: Destination) => {
    props.onClose();
    if (target.kind === "download") props.onDownload(target.url);
    else props.onVisit(target.url);
  };
  const submit = () => {
    const target = untracked(to);
    if (target !== null) go(target);
  };
  const type = (value: string) => {
    edited.set(true);
    pasteNote.set(null);
    text.set(value);
  };
  const paste = async () => {
    pasteNote.set(null);
    try {
      const pasted = (await native.clipboard.read()).text?.trim() ?? "";
      const target = pastedDestination(pasted, untracked(searchEngine));
      if (pasted === "") pasteNote.set(t("mobileClipboardEmpty"));
      else if (target !== null) go(target);
      else {
        // 不是链接：放进输入框，看过再决定要不要搜索。
        type(pasted.replace(/\s+/g, " "));
        field?.focus();
      }
    } catch (error) {
      if (!isCancelled(error)) pasteNote.set(reasonOf(error));
    }
  };

  const motion = createMotion({
    enter: { keyframes: { opacity: [0, 1] }, ignoreReduceMotion: true },
    duration: duration.fast,
    easing: "easeOut",
  });
  return (
    <View class="absolute inset-0 bg-background" style={motion.style} testID="browser-address">
      <View class={`flex-row items-start gap-1 pb-2 pt-1 ${PAGE_COLUMN} ${PAGE_MARGIN}`}>
        <View class="-ml-3">
          <IconButton icon="arrow-left" label={t("back")} onPress={() => props.onClose()} />
        </View>
        <View class="min-w-0 flex-1">
          <Field
            ref={(node) => {
              field = node;
            }}
            label={t("appBrowserAddress")}
            hideLabel
            placeholder={t("appBrowserAddress")}
            hint={browserFeatures()?.proxy === false ? t("appBrowserNoProxy") : undefined}
            value={text()}
            onChange={type}
            kind="url"
            clearable
            autoFocus
            selectOnFocus={!edited()}
            returnKey="go"
            onSubmit={submit}
            testID="browser-address-input"
          />
        </View>
      </View>
      <List
        class="min-h-0 flex-1"
        each={rows()}
        keyExtractor={(row) => row.key}
        estimatedItemSize={56}
        keyboardDismissMode="on-drag"
        keyboardShouldPersistTaps="handled"
        contentStyle={{ paddingBottom: Math.max(keyboardFrame().height, safeArea().bottom) + 16 }}
        testID="browser-suggestions"
      >
        {(row) => (
          <>
            <If when={as(row(), "go")}>{(first) => <GoRow to={first().to} text={text().trim()} onPress={() => go(first().to)} />}</If>
            <If when={as(row(), "paste")}>
              <ResultRow
                title={t("appBrowserPasteOpen")}
                query=""
                icon="clipboard-paste"
                detail={pasteNote() ?? undefined}
                onPress={() => void paste()}
                testID="browser-paste"
              />
            </If>
            <If when={as(row(), "header")}>
              {(header) => (
                <View class={`pt-3 ${PAGE_COLUMN}`}>
                  <SectionHeader title={t(header().list === "bookmarks" ? "appBrowserBookmarks" : "appBrowserRecent")} />
                </View>
              )}
            </If>
            <If when={as(row(), "page")}>
              {(hit) => {
                const site = () => shortUrl(hit().page.url);
                const inSite = () => query() !== "" && site().toLowerCase().includes(query());
                return (
                  <ResultRow
                    title={hit().page.title || siteOf(hit().page.url)}
                    query={query()}
                    icon={hit().bookmarked ? "bookmark" : "history"}
                    detail={inSite() ? excerpt(site(), query()) : site()}
                    detailHit={inSite()}
                    onPress={() => go({ kind: "page", url: hit().page.url })}
                    testID={hit().key}
                  />
                );
              }}
            </If>
          </>
        )}
      </List>
    </View>
  );
}

const GO_ICONS: Record<Destination["kind"], IconName> = { page: "globe", search: "search", download: "download" };

/** 回车会做的事；按下它与按回车相同。 */
function GoRow(props: { to: Destination; text: string; onPress: () => void }): JSX.Element {
  const title = () => {
    if (props.to.kind === "page") return t("appBrowserGoOpen", { site: siteOf(props.to.url) });
    return props.to.kind === "download" ? t("appBrowserGoDownload") : t("appBrowserGoSearch", { text: props.text });
  };
  const detail = () =>
    props.to.kind === "search" ? t("appBrowserGoSearchBy", { engine: t(ENGINES[searchEngine()].label) }) : withoutLogin(props.to.url);
  return (
    <View class={`pb-1 ${PAGE_COLUMN} ${PAGE_MARGIN}`}>
      <View
        class="min-h-14 flex-row items-center gap-3 self-stretch rounded-control bg-primary-soft px-3 py-2 transition-colors duration-120 ease-out active:bg-muted"
        accessible
        focusable
        role="button"
        accessibilityLabel={`${title()}, ${detail()}`}
        accessibilityHint={t("appBrowserGoHint")}
        onPress={() => props.onPress()}
        testID="browser-go"
      >
        <Icon name={GO_ICONS[props.to.kind]} size={20} tone="primary" />
        <View class="min-w-0 flex-1 gap-0.5">
          <Text weight="medium" lines={2}>
            {title()}
          </Text>
          <Text variant="meta" tone="muted" lines={1} ellipsis="middle">
            {detail()}
          </Text>
        </View>
      </View>
    </View>
  );
}
