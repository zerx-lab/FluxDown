// 同名文件：全部待处理的合在一个面板。先给所有文件选一种处理方式，再按需单独改某一个。
import type { JSX } from "nsh";
import { computed, List, signal, View } from "nsh";
import { fmt, t } from "../../i18n";
import type { FileExistsKind } from "../../shared/downloads";
import { bulkActions, collectFileConflicts, earliestDeadline } from "../../shared/downloads";
import type { FileExistsAction, SelectionOutcome } from "../../shared/protocol";
import { folderName, type SelectionRequest, type SheetControl, toast } from "../../shell";
import { ActionMenu, Button, Card, FileIcon, hairline, Section, Sheet, Text } from "../../ui";
import { answer, explainClosing, isSubmitted } from "./answer";
import { AnswerBar, ChoiceRow } from "./parts";

type Conflict = SelectionRequest<"fileExists">;

const NAMES = { rename: "fileConflictRename", overwrite: "fileConflictOverwrite", skip: "fileConflictSkip" } as const;
const ALL = { rename: "fileConflictRenameAll", overwrite: "fileConflictOverwriteAll", skip: "fileConflictSkipAll" } as const;
const ONE_RESULT = { rename: "appConflictRename", overwrite: "appConflictOverwrite", skip: "appConflictSkip" } as const;
const MANY_RESULT = {
  rename: "appConflictRenameMany",
  overwrite: "appConflictOverwriteMany",
  skip: "appConflictSkipMany",
} as const;

const existing = (kind: FileExistsKind): string =>
  kind.existingSize === undefined ? t("fileConflictSizeUnknown") : fmt.bytes(kind.existingSize);
const incoming = (kind: FileExistsKind): string =>
  kind.incomingSize === undefined || kind.incomingSize <= 0 ? t("fileConflictSizeUnknown") : fmt.bytes(kind.incomingSize);

function hintOf(action: FileExistsAction, kind: FileExistsKind | undefined): string | undefined {
  if (action === "overwrite") return t("fileConflictOverwriteHint");
  if (action === "skip") return t("fileConflictSkipHint");
  return kind === undefined ? undefined : t("fileConflictRenameAs", { name: kind.renamePreview });
}

export function ConflictSheet(props: { requests: readonly Conflict[]; sheet: SheetControl }): JSX.Element {
  const sheet = explainClosing(props.sheet, () => props.requests);
  const preset = props.requests[0]?.defaultChoice;
  /** 没有单独改过的文件用它；之后到达的同名文件也用它。 */
  const common = signal<FileExistsAction>(preset?.kind === "fileExists" ? preset.action : "rename");
  const own = signal<ReadonlyMap<string, FileExistsAction>>(new Map());
  const error = signal<string | null>(null);

  const conflicts = computed(() => collectFileConflicts(props.requests));
  const single = () => (props.requests.length === 1 ? props.requests[0] : undefined);
  const actionOf = (request: Conflict): FileExistsAction => {
    const wanted = own().get(request.requestId) ?? common();
    return wanted === "skip" && !request.kind.actions.includes("skip") ? "rename" : wanted;
  };
  /** 全部文件处理方式相同时是哪一种；不同时为 null。 */
  const uniform = computed(() => {
    const [first, ...rest] = props.requests.map(actionOf);
    return first !== undefined && rest.every((action) => action === first) ? first : null;
  });
  const busy = () => props.requests.some(({ requestId }) => isSubmitted(requestId));

  /** 全部按这次的选择处理了才返回 true。 */
  const send = async (outcomeOf: (request: Conflict) => SelectionOutcome): Promise<boolean> => {
    error.set(null);
    const result = await answer(props.requests, outcomeOf);
    error.set(result.error);
    return result.error === null && result.gone.length === 0;
  };
  const cancel = async () => {
    if (await send(() => ({ kind: "cancelled" }))) toast.show({ text: t("mobileSelectionCancelled") });
  };
  const chooseAll = (action: FileExistsAction) => {
    own.set(new Map());
    common.set(action);
  };
  const label = () => {
    const action = uniform();
    if (single() !== undefined) return t(ONE_RESULT[action ?? "rename"]);
    const n = props.requests.length;
    return action === null ? t("appConflictMixedMany", { n }) : t(MANY_RESULT[action], { n });
  };

  return (
    <Sheet
      {...sheet}
      title={single() ? t("fileConflictTitle") : t("fileConflictTitleMany", { count: props.requests.length })}
      footer={
        <AnswerBar
          label={label()}
          busy={busy()}
          error={error()}
          onConfirm={() => void send((request) => ({ kind: "fileExists", action: actionOf(request) }))}
          deadline={{ deadlineUnixMs: earliestDeadline(conflicts()) ?? Number.MAX_SAFE_INTEGER }}
          countdown={(seconds) => t("fileConflictAutoRenameIn", { seconds })}
          cancel={{
            label: single() ? t("cancel") : t("fileConflictCancelAll"),
            hint: t("fileConflictCancelHint"),
            onPress: () => void cancel(),
          }}
        />
      }
    >
      <If when={single()}>{(request) => <Comparison kind={request().kind} />}</If>
      <Card>
        <Each of={bulkActions(conflicts())} key={(action) => action}>
          {(action, index) => (
            <ChoiceRow
              title={t(single() ? NAMES[action()] : ALL[action()])}
              detail={hintOf(action(), single()?.kind)}
              selected={uniform() === action()}
              disabled={busy()}
              divided={index() > 0}
              onSelect={() => chooseAll(action())}
              testID={`conflict-${action()}`}
            />
          )}
        </Each>
      </Card>
      <If when={!single()}>
        <Section title={t("appConflictEach")}>
          <List viewport="parent" each={props.requests} keyExtractor={(request) => request.requestId} estimatedItemSize={72}>
            {(request, index) => (
              <ConflictRow
                request={request()}
                action={actionOf(request())}
                divided={index() > 0}
                disabled={busy()}
                onChoose={(action) => own.update((actions) => new Map([...actions, [request().requestId, action]]))}
              />
            )}
          </List>
        </Section>
      </If>
    </Sheet>
  );
}

/** 已有文件与新下载并排比较，帮用户判断是不是同一个。 */
function Comparison(props: { kind: FileExistsKind }): JSX.Element {
  const modified = () =>
    props.kind.existingModifiedUnixMs === undefined
      ? undefined
      : t("fileConflictModified", { time: fmt.dateTime(props.kind.existingModifiedUnixMs / 1000) });
  const same = () => props.kind.existingSize !== undefined && props.kind.existingSize > 0 && props.kind.existingSize === props.kind.incomingSize;
  return (
    <View class="gap-4">
      <View class="flex-row items-center gap-3">
        <FileIcon name={props.kind.fileName} />
        <View class="min-w-0 flex-1 gap-0.5">
          <Text weight="medium" lines={3}>
            {props.kind.fileName}
          </Text>
          <Text variant="meta" tone="muted" lines={1} ellipsis="middle">
            {folderName(props.kind.saveDir)}
          </Text>
        </View>
      </View>
      <View class="flex-row gap-4">
        <Side title={t("fileConflictExisting")} size={existing(props.kind)} note={modified()} />
        <Side title={t("fileConflictIncoming")} size={incoming(props.kind)} note={same() ? t("appConflictSameSize") : undefined} />
      </View>
    </View>
  );
}

function Side(props: { title: string; size: string; note?: string }): JSX.Element {
  return (
    <View class="min-w-0 flex-1 gap-0.5">
      <Text variant="meta" tone="muted">
        {props.title}
      </Text>
      <Text variant="body-strong" numeric>
        {props.size}
      </Text>
      <If when={props.note}>
        {(note) => (
          <Text variant="meta" tone="muted" numeric>
            {note()}
          </Text>
        )}
      </If>
    </View>
  );
}

interface ConflictRowProps {
  request: Conflict;
  action: FileExistsAction;
  divided: boolean;
  disabled: boolean;
  onChoose: (action: FileExistsAction) => void;
}

function ConflictRow(props: ConflictRowProps): JSX.Element {
  const kind = () => props.request.kind;
  const actions = (): FileExistsAction[] => (kind().actions.includes("skip") ? ["rename", "overwrite", "skip"] : ["rename", "overwrite"]);
  return (
    <View class="min-h-16 flex-row items-center gap-3 py-2.5 pl-4 pr-2">
      <If when={props.divided}>
        <View class="absolute left-4 right-0 top-0 bg-border" style={{ height: hairline() }} />
      </If>
      <View class="min-w-0 flex-1 gap-0.5">
        <Text lines={1} ellipsis="middle">
          {kind().fileName}
        </Text>
        <Text variant="meta" tone="muted" numeric>
          {t("appConflictSizes", { existing: existing(kind()), incoming: incoming(kind()) })}
        </Text>
      </View>
      <ActionMenu
        title={kind().fileName}
        trigger={
          <Button
            variant="secondary"
            size="sm"
            icon="chevron-down"
            label={t(NAMES[props.action])}
            accessibilityHint={kind().fileName}
            disabled={props.disabled}
            testID={`conflict-menu-${props.request.requestId}`}
          />
        }
        items={actions().map((action) => ({
          id: action,
          label: t(NAMES[action]),
          detail: hintOf(action, kind()),
          checked: action === props.action,
          onSelect: () => props.onChoose(action),
        }))}
      />
    </View>
  );
}
