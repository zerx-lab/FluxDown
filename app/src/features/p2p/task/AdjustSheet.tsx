// 批量调整文件：点按或沿左侧划过连续选择，再一次设好优先级。
import type { JSX } from "nsh";
import { cleanup, computed, List, signal, untracked, View } from "nsh";
import { fmt, t, translate } from "../../../i18n";
import { PRIORITY_LEVELS, priorityLabelKey, type PriorityLevel, priorityLevel, targetLevel } from "../../../shared/downloads";
import { type BtDirectory, btSelectionStats, btSetMany, btTreeView } from "../../../shared/files";
import type { BtFilesDto } from "../../../shared/protocol";
import { toast } from "../../../shell";
import { session } from "../../../store";
import {
  ActionMenu,
  Banner,
  Button,
  EmptyState,
  FileIcon,
  Icon,
  Row,
  SearchField,
  SelectableRow,
  Sheet,
} from "../../../ui";
import { checkOf, type FilesByIndex, indexSelection } from "./fileIndex";
import { changePriority, type Refusal } from "./files";
import type { Poll } from "./poll";

const NONE: ReadonlySet<number> = new Set();
const OPEN: ReadonlySet<string> = new Set();

export function AdjustSheet(props: {
  open: boolean;
  onClose: () => void;
  taskId: string;
  poll: Poll<BtFilesDto>;
  tree: BtDirectory;
  byIndex: FilesByIndex;
}): JSX.Element {
  const selected = signal<ReadonlySet<number>>(NONE);
  const query = signal("");
  const busy = signal(false);
  const refused = signal<Refusal | null>(null);
  // 换主机会重建整页：之后回来的原因只能用提示条说。
  let gone = false;
  cleanup(() => {
    gone = true;
  });
  const files = () => props.poll.data()?.files ?? [];
  // 没有选中时不必扫描，面板关着也就没有开销。
  const stats = computed(() => {
    // 大小变了树就会重建；只有进度变化时不必重算。
    void props.tree;
    return selected().size === 0 ? { count: 0, size: 0 } : btSelectionStats(untracked(files), selected());
  });
  const level = computed(() => (selected().size === 0 ? null : targetLevel(files(), selected())));

  const apply = async (level: PriorityLevel) => {
    if (untracked(busy)) return;
    busy.set(true);
    refused.set(null);
    const failed = await changePriority(props.poll, props.taskId, untracked(selected), level);
    busy.set(false);
    if (failed === null) props.onClose();
    else if (!gone && untracked(() => props.open)) refused.set(failed);
    // 等答复时面板已经关掉。
    else toast.show(failed);
  };
  return (
    <Sheet
      open={props.open}
      onClose={() => props.onClose()}
      onExited={() => {
        selected.set(NONE);
        query.set("");
        refused.set(null);
      }}
      title={t("appPeerAdjustTitle")}
      description={
        stats().count === 0 ? t("appPeerAdjustHint") : t("appPeerAdjustPicked", { n: stats().count, size: fmt.bytes(stats().size) })
      }
      size="full"
      scroll={false}
      padded={false}
      pinned={
        <SearchField value={query()} onChange={(value) => query.set(value)} placeholder={t("btFileSearchPlaceholder")} />
      }
      footer={
        <View class="gap-2">
          <If when={refused()}>{(shown) => <Banner tone={shown().tone} title={shown().text} />}</If>
          <ActionMenu
            title={t("btFileColumnPriority")}
            placement="top"
            items={PRIORITY_LEVELS.map((item) => ({
              id: item,
              label: translate(priorityLabelKey(item)),
              checked: level() === item,
              onSelect: () => void apply(item),
            }))}
            trigger={<Button block label={t("appPeerSetPriority")} busy={busy()} disabled={stats().count === 0 || session.readonly()} />}
          />
        </View>
      }
      testID="bt-adjust"
    >
      <If when={props.open}>
        <Choices
          tree={props.tree}
          query={query()}
          byIndex={props.byIndex}
          selected={selected()}
          onSelect={(next) => selected.set(next)}
        />
      </If>
    </Sheet>
  );
}

function Choices(props: {
  tree: BtDirectory;
  query: string;
  byIndex: FilesByIndex;
  selected: ReadonlySet<number>;
  onSelect: (selected: ReadonlySet<number>) => void;
}): JSX.Element {
  const view = computed(() =>
    btTreeView(props.tree, { query: props.query, category: "all", extension: "" }, { column: "name", direction: "ascending" }, OPEN),
  );
  const included = computed(() => (props.query.trim() === "" ? null : new Set(view().matching)));
  const directories = computed(() => indexSelection(props.tree, props.selected, included()));
  const directoryOn = (path: string) => {
    const stats = directories().get(path);
    return stats !== undefined && checkOf(stats) === true;
  };
  /** 根目录的合计就是全部匹配项。 */
  const all = () => directoryOn(props.tree.path);
  return (
    <List
      class="flex-1"
      each={view().rows}
      keyExtractor={(row) => row.key}
      estimatedItemSize={64}
      header={
        <View class="items-start px-4 pb-2">
          <Button
            variant="ghost"
            size="sm"
            label={all() ? t("btFileDeselectMatches") : t("btFileSelectMatches")}
            disabled={view().matching.length === 0}
            onPress={() => props.onSelect(btSetMany(props.selected, view().matching, !all()))}
          />
        </View>
      }
      empty={<EmptyState icon="search" title={t("appPeerFilesNoMatch")} />}
    >
      {(row, index) => {
        const indices = () => {
          const current = row();
          return current.type === "dir" ? current.indices : [current.file.index];
        };
        const detail = () => {
          const current = row();
          if (current.type === "dir") return `${t("appPeerFilesCount", { n: current.indices.length })} · ${fmt.bytes(current.size)}`;
          const size = fmt.bytes(current.file.size);
          const file = props.byIndex[current.file.index];
          return file === undefined ? size : `${size} · ${translate(priorityLabelKey(priorityLevel(file.priority)))}`;
        };
        const on = () => {
          const current = row();
          return current.type === "dir" ? directoryOn(current.path) : props.selected.has(current.file.index);
        };
        return (
          <SelectableRow
            selecting
            selected={on()}
            onSelect={(next) => props.onSelect(btSetMany(props.selected, indices(), next))}
            accessibilityLabel={`${row().name} ${detail()}`}
            testID={`bt-pick-${row().key}`}
          >
            <View style={{ paddingLeft: Math.min(row().depth, 4) * 16 }}>
              <Row
                title={row().name}
                description={detail()}
                leading={row().type === "dir" ? <Icon name="folder" size={24} tone="muted" /> : <FileIcon name={row().name} />}
                accessory="none"
                separator={index() > 0}
              />
            </View>
          </SelectableRow>
        );
      }}
    </List>
  );
}
