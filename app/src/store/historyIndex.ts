// 历史列表的索引：把任务筛选、归组、排序成行。
// 任务很多时整份整理要一两秒，因此分成小段做，做完之前沿用上一份；整理好以后，变化的任务只移动它自己。
import type { BucketInfo, CategoryIndex, DownloadTaskView, GroupTally, RowKey } from "../shared/downloads";
import { LOCAL_DEVICE } from "../shared/downloads";
import type { GroupDto, QueueDto, TaskDto } from "../shared/protocol";
import { touchedTaskIds } from "../shared/reducer";
import type { BucketOf } from "./downloadBuckets";
import { bucketsBy, UNTITLED } from "./downloadBuckets";
import type { DownloadFilters, DownloadOrder, Tallied } from "./downloadOptions";
import { STATUS_STATES } from "./downloadOptions";
import type { Bucket } from "./historyBucket";
import { bucketIn } from "./historyBucket";
import type { Compare, Facts, TaskFacts } from "./historyFacts";
import { comparator, factsOfGroup, tagsOf, viewOf } from "./historyFacts";
import type { HistoryList } from "./historyList";
import { listOf } from "./historyList";
import type { Slot } from "./historyTasks";
import { HistoryTasks, STEP } from "./historyTasks";
import type { Steps } from "./slices";
import { finish, runSteps } from "./slices";

/** 不超过这么多任务时一次做完，不分段。 */
const SMALL_TABLE = 512;
/** 一次有更多的行要放，整份重新整理更快。 */
const MANY_ROWS = 64;
/** 一次有更多的任务变化，就分段读入。 */
const MANY_TASKS = 1024;

/** 决定列表长什么样的全部条件；任何一项变化都要整份重新整理。 */
export interface Recipe extends DownloadFilters, DownloadOrder {
  readonly categories: CategoryIndex;
  readonly groups: readonly GroupDto[];
  readonly queues: readonly QueueDto[];
  /** 换语言、过零点时标题要重写。 */
  readonly language: string;
  readonly today: string;
}

export interface IndexInput {
  readonly tasks: readonly TaskDto[];
  readonly remote: readonly DownloadTaskView[];
  /** 在传输面板里、不进列表的任务。 */
  readonly panel: readonly string[];
  readonly recipe: Recipe;
  /** 只增删，不换位置。 */
  readonly holding: boolean;
  /** 手指按在列表上：整份重排也等着。 */
  readonly held: boolean;
}

interface Layout {
  readonly recipe: Recipe;
  readonly known: ReadonlyMap<string, GroupDto>;
  readonly compare: Compare;
  readonly bucketOf: BucketOf;
}

const NO_IDS: ReadonlySet<string> = new Set();

const sameRecipe = (left: Recipe, right: Recipe): boolean =>
  (Object.keys(left) as (keyof Recipe)[]).every((key) => Object.is(left[key], right[key]));

function layoutOf(recipe: Recipe): Layout {
  const { queues, categories, groupBy, sortKey } = recipe;
  return {
    recipe,
    known: new Map(recipe.groups.map((group) => [group.groupId, group])),
    compare: comparator(recipe),
    bucketOf: bucketsBy(groupBy, { queues, categories, byCompletion: sortKey === "completed_at", now: new Date() }),
  };
}

function passes(facts: TaskFacts, { status, category, queueId, tag, deviceId, categories }: Recipe): boolean {
  if (!(status === "seeding" ? facts.seeding : STATUS_STATES[status].includes(facts.state))) return false;
  if (queueId !== null && (facts.task === null || facts.queueId !== queueId)) return false;
  if (deviceId !== null && (facts.remote?.toDevice ?? LOCAL_DEVICE) !== deviceId) return false;
  if (tag !== null && !tagsOf(facts).includes(tag)) return false;
  if (category === null) return true;
  const view = viewOf(facts);
  return view !== null && categories.matches(category, view);
}

/** 分组按显示的先后。 */
const inOrder = (buckets: ReadonlyMap<string, Bucket>): Bucket[] => [...buckets.values()].sort(byHeading);

const byHeading = ({ info: left }: Bucket, { info: right }: Bucket): number =>
  left.order - right.order || (left.label < right.label ? -1 : left.label > right.label ? 1 : 0);

export class HistoryIndex {
  /** 行、顺序或标题每变一次加一。 */
  version = 0;
  /** 原有的行换过位置就加一；增删行、整份重排后先后没变都不算。 */
  moves = 0;

  private readonly data = new HistoryTasks();
  private readonly folders = new Map<string, Slot>();
  private buckets = new Map<string, Bucket>();
  /** 现有的行按它整理；`null` = 还没有整理好，不能就地改。 */
  private layout: Layout | null = null;
  private postponed = false;
  private work: { recipe: Recipe; steps: Steps } | null = null;

  /** 各状态的任务数，不受筛选影响。 */
  get counts(): Readonly<Record<Tallied, number>> {
    return this.data.counts;
  }

  /** 整份整理做到一半。 */
  get busy(): boolean {
    return this.work !== null;
  }

  /** 有变化在等可以换位置的时候。 */
  get waiting(): boolean {
    return this.postponed || this.data.changed.size > 0 || this.data.regroup.size > 0;
  }

  tally(groupId: string): GroupTally | undefined {
    return this.data.tally(groupId);
  }

  remoteView(key: RowKey): DownloadTaskView | undefined {
    return this.data.slots.get(key)?.facts.remote ?? undefined;
  }

  /** 跟上 `input`，做完返回真。任务很多时在 `pause()` 为真处停下并返回假，再次调用时接着做。 */
  update(input: IndexInput, pause: () => boolean): boolean {
    const stop = input.tasks.length <= SMALL_TABLE ? () => false : pause;
    for (;;) {
      if (this.work !== null && !sameRecipe(this.work.recipe, input.recipe)) this.work = null;
      this.work ??= this.plan(input);
      if (this.work === null) return true;
      if (!runSteps(this.work.steps, stop)) return false;
      this.work = null;
    }
  }

  list(collapsed: ReadonlySet<string>): HistoryList {
    return listOf(
      inOrder(this.buckets).map((bucket) => {
        const { key, label } = bucket.info;
        const rows = bucket.publish();
        if (bucket.info === UNTITLED) return { header: null, rows };
        const folded = collapsed.has(key);
        const header = { type: "bucket", key, label, count: bucket.count, collapsed: folded } as const;
        return { header, rows: folded ? [] : rows };
      }),
    );
  }

  /** 变化不多时就地改好，返回 `null`；否则给出要分段做的整理。 */
  private plan(input: IndexInput): { recipe: Recipe; steps: Steps } | null {
    const { tasks, recipe } = input;
    const { data, layout } = this;
    const touched = tasks === data.tasks ? NO_IDS : touchedTaskIds(data.tasks, tasks);
    const few = touched !== null && touched.size <= MANY_TASKS;
    const ready = layout !== null && sameRecipe(layout.recipe, recipe);
    this.postponed = !few && ready && input.held;
    if (this.postponed) return null;
    if (few) finish(data.read(tasks, touched));
    data.readRemote(input.remote);
    data.readPanel(input.panel);
    if (few && ready) {
      if (data.changed.size + data.regroup.size <= MANY_ROWS) {
        this.placeChanged(layout, input.holding);
        return null;
      }
      if (input.held) return null;
    }
    return { recipe, steps: this.arrange(input, touched) };
  }

  private *arrange({ tasks, recipe }: IndexInput, touched: ReadonlySet<string> | null): Steps {
    const { data } = this;
    this.layout = null;
    if (tasks !== data.tasks) yield* data.read(tasks, touched);
    data.changed.clear();
    data.regroup.clear();
    this.folders.clear();
    const layout = layoutOf(recipe);
    const buckets = new Map<string, Bucket>();
    let step = 0;
    for (const slot of data.slots.values()) {
      const info = this.infoOf(slot.facts, layout);
      slot.placed = info === null ? null : slot.facts;
      slot.bucket = info === null ? null : bucketIn(buckets, info);
      slot.bucket?.append(slot.facts);
      if (++step % STEP === 0) yield;
    }
    for (const group of layout.known.values()) {
      const folder = yield* this.fold(group, layout);
      if (folder === null) continue;
      const bucket = bucketIn(buckets, folder.info);
      bucket.append(folder.facts);
      this.folders.set(group.groupId, { facts: folder.facts, placed: folder.facts, bucket });
    }
    for (const bucket of buckets.values()) yield* bucket.sort(layout.compare);
    if (yield* this.reordered(layout.compare)) this.moves += 1;
    this.buckets = buckets;
    this.layout = layout;
    this.version += 1;
  }

  /** 每一行都重新放好以后，`buckets` 里原来的先后还对不对。 */
  private *reordered(compare: Compare): Steps<boolean> {
    let last: { placed: Facts; bucket: Bucket } | null = null;
    let step = 0;
    for (const old of inOrder(this.buckets)) {
      for (const row of old.publish()) {
        if (++step % STEP === 0) yield;
        const slot = row.type === "group" ? this.folders.get(row.groupId) : this.data.slots.get(row.key);
        if (slot === undefined || slot.placed === null || slot.bucket === null) continue;
        const { placed, bucket } = slot;
        if (last !== null && (last.bucket === bucket ? compare(last.placed, placed) : byHeading(last.bucket, bucket)) > 0) {
          return true;
        }
        last = { placed, bucket };
      }
    }
    return false;
  }

  /** 单独成行时所在的分组；在面板里、并进任务组或不符合筛选时为 `null`。 */
  private infoOf(facts: TaskFacts, { recipe, known, bucketOf }: Layout): BucketInfo | null {
    if (facts.task !== null && (known.has(facts.groupId) || this.data.shownInPanel(facts.task.taskId))) return null;
    return passes(facts, recipe) ? bucketOf(facts, null) : null;
  }

  /** 任务组的一行；没有符合筛选的成员时为 `null`。 */
  private *fold(group: GroupDto, layout: Layout): Steps<{ facts: Facts; info: BucketInfo } | null> {
    const members: TaskFacts[] = [];
    let step = 0;
    for (const { facts } of this.data.members(group.groupId)) {
      if (passes(facts, layout.recipe)) members.push(facts);
      if (++step % STEP === 0) yield;
    }
    if (members.length === 0) return null;
    const facts = factsOfGroup(group, members, layout.compare);
    return { facts, info: layout.bucketOf(facts, members) };
  }

  private placeChanged(layout: Layout, holding: boolean): void {
    const { slots, changed, regroup } = this.data;
    for (const slot of changed) {
      const present = slots.get(slot.facts.key) === slot;
      const info = present ? this.infoOf(slot.facts, layout) : null;
      if (this.place(slot, info, layout, holding)) changed.delete(slot);
    }
    for (const groupId of regroup) if (this.placeGroup(groupId, layout, holding)) regroup.delete(groupId);
  }

  private placeGroup(groupId: string, layout: Layout, holding: boolean): boolean {
    const group = layout.known.get(groupId);
    const folder = group === undefined ? null : finish(this.fold(group, layout));
    let slot = this.folders.get(groupId);
    if (folder === null) {
      this.folders.delete(groupId);
      return slot === undefined || this.place(slot, null, layout, holding);
    }
    if (slot === undefined) {
      slot = { facts: folder.facts, placed: null, bucket: null };
      this.folders.set(groupId, slot);
    }
    slot.facts = folder.facts;
    return this.place(slot, folder.info, layout, holding);
  }

  /** 放到该在的位置；要换位置而此刻不许时原样不动并返回假。 */
  private place(slot: Slot, info: BucketInfo | null, { compare }: Layout, holding: boolean): boolean {
    const { facts, placed, bucket } = slot;
    if (placed !== null && bucket !== null) {
      const stays = info !== null && bucket.info.key === info.key && compare(placed, facts) === 0;
      // 任务行的内容由界面按键读；任务组行自带名称与成员，要换成新的。
      if (stays && facts.type === "task") return true;
      if (!stays && info !== null && holding) return false;
      bucket.remove(placed, compare);
      if (bucket.empty) this.buckets.delete(bucket.info.key);
      if (!stays && info !== null) this.moves += 1;
    } else if (info === null) {
      return true;
    }
    this.version += 1;
    slot.placed = info === null ? null : facts;
    slot.bucket = info === null ? null : bucketIn(this.buckets, info);
    slot.bucket?.insert(facts, compare);
    return true;
  }
}
