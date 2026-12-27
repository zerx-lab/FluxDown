// 承载全局面板：每个面板一份新视图，退场后换下一个。
import type { JSX } from "nsh";
import { computed, effect, ErrorBoundary, untracked, View } from "nsh";
import { t } from "../i18n";
import { session } from "../store";
import { EmptyState, Sheet, SheetAsks } from "../ui";
import { HostSheet } from "./HostScoped";
import { type PageScope, PageScopeContext } from "./page";
import { isHostSheet, type SelectionRequest, type SheetControl, selectionEntry, sheetComponent } from "./registry";
import { reportCrash } from "./report";
import { pendingSelections } from "./selections";
import { closeSheets, currentSheet, dismissSheet, leaveSheet, type SheetEntry, sheetExited, sheetMounted } from "./sheets";
import { hasUnsaved } from "./unsaved";
import { appVisible } from "./visibility";

export function SheetHost(): JSX.Element {
  // 换主机后，属于旧主机的面板关闭，还在排队的不再显示。
  effect(() => {
    const current = session.current();
    closeSheets(({ sheet, session: own }) => own !== current && isHostSheet(sheet.name));
  });
  const shown = () => {
    const entry = currentSheet();
    return entry === null ? [] : [entry];
  };
  return (
    <Each of={shown()} key={(entry) => entry.key}>
      {(entry) => <SheetView entry={entry()} />}
    </Each>
  );
}

function SheetView(props: { entry: SheetEntry }): JSX.Element {
  const entry = props.entry;
  const control: SheetControl = {
    get open() {
      return entry.open();
    },
    onClose: (event) => (event === undefined ? dismissSheet(entry) : leaveSheet(entry)),
    onExited: () => sheetExited(entry),
  };
  const scope: PageScope = {
    entry: null,
    store: null,
    session: null,
    unsaved: entry.unsaved,
    close: null,
    active: appVisible,
  };
  const { sheet } = entry;
  effect(() => untracked(() => sheetMounted(entry)));
  const content = () => {
    if (sheet.name === "selection") return <SelectionSheet requestId={sheet.requestId} sheet={control} />;
    const Component = sheetComponent(sheet.name);
    if (Component === undefined) return <MissingSheet sheet={control} />;
    if (!isHostSheet(sheet.name)) return <Component params={sheet} sheet={control} />;
    return <HostSheet session={entry.session} content={() => <Component params={sheet} sheet={control} />} />;
  };
  return (
    <PageScopeContext.Provider value={scope}>
      <SheetAsks.Provider value={() => hasUnsaved(entry)}>
        <ErrorBoundary
          fallback={(error) => {
            reportCrash(`sheet ${sheet.name}`, error);
            return <BrokenSheet sheet={control} />;
          }}
        >
          {content()}
        </ErrorBoundary>
      </SheetAsks.Provider>
    </PageScopeContext.Provider>
  );
}

function SelectionSheet(props: { requestId: string; sheet: SheetControl }): JSX.Element {
  const requestId = props.requestId;
  // 种类在打开时确定；之后请求消失，退场中的面板仍显示最后的内容。
  const type = untracked(pendingSelections).find((request) => request.requestId === requestId)?.kind.type;
  const entry = type === undefined ? undefined : selectionEntry(type);
  const live = computed(() =>
    pendingSelections().filter((request) =>
      entry?.grouped ? request.kind.type === type : request.requestId === requestId,
    ),
  );
  const requests = computed<readonly SelectionRequest[]>((previous) => {
    const current = live() as readonly SelectionRequest[];
    return current.length > 0 || previous === undefined ? current : previous;
  });
  effect(() => {
    if (live().length === 0) props.sheet.onClose();
  });
  if (entry === undefined) return <MissingSheet sheet={props.sheet} />;
  const Component = entry.component;
  return <Component requests={requests()} sheet={props.sheet} />;
}

/** 没有登记的面板：说清楚，能关掉。 */
function MissingSheet(props: { sheet: SheetControl }): JSX.Element {
  return (
    <Sheet {...props.sheet} title={t("appMissingTitle")}>
      <EmptyState icon="circle-question-mark" title={t("appMissingTitle")} message={t("appMissingMessage")} />
    </Sheet>
  );
}

function BrokenSheet(props: { sheet: SheetControl }): JSX.Element {
  return (
    <Sheet {...props.sheet} title={t("appBrokenTitle")}>
      <View>
        <EmptyState icon="triangle-alert" title={t("appBrokenTitle")} message={t("appBrokenMessage")} />
      </View>
    </Sheet>
  );
}
