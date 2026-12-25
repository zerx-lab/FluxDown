// 历史列表里一个分组的行，按顺序排好。
import type { BucketInfo } from "../shared/downloads";
import type { Compare, Facts } from "./historyFacts";
import type { Steps } from "./slices";
import { sortInSteps } from "./slices";

/** 一行算几个任务。 */
const weightOf = (facts: Facts): number => (facts.type === "group" ? facts.count : 1);

/** 第一个不排在 `facts` 前面的下标。 */
function lowerBound(rows: readonly Facts[], facts: Facts, compare: Compare): number {
  let low = 0;
  let high = rows.length;
  while (low < high) {
    const middle = (low + high) >>> 1;
    if (compare(rows[middle], facts) < 0) low = middle + 1;
    else high = middle;
  }
  return low;
}

export class Bucket {
  readonly info: BucketInfo;
  /** 任务数，任务组按成员计。 */
  count = 0;
  private rows: Facts[] = [];
  /** 已经交给列表，要改先复制。 */
  private published = false;

  constructor(info: BucketInfo) {
    this.info = info;
  }

  get empty(): boolean {
    return this.rows.length === 0;
  }

  /** 交给列表；之后的改动不影响交出去的这一份。 */
  publish(): readonly Facts[] {
    this.published = true;
    return this.rows;
  }

  /** 整份整理时用：先全部放进来，再 `sort` 一次。 */
  append(facts: Facts): void {
    this.rows.push(facts);
    this.count += weightOf(facts);
  }

  *sort(compare: Compare): Steps {
    this.rows = yield* sortInSteps(this.rows, compare);
  }

  /** 插到该在的位置。 */
  insert(facts: Facts, compare: Compare): void {
    const rows = this.own();
    rows.splice(lowerBound(rows, facts, compare), 0, facts);
    this.count += weightOf(facts);
  }

  /** `facts` 是排进来时的字段。 */
  remove(facts: Facts, compare: Compare): void {
    const rows = this.own();
    rows.splice(lowerBound(rows, facts, compare), 1);
    this.count -= weightOf(facts);
  }

  private own(): Facts[] {
    if (this.published) {
      this.rows = this.rows.slice();
      this.published = false;
    }
    return this.rows;
  }
}

/** 所在的分组，没有就新建。 */
export function bucketIn(buckets: Map<string, Bucket>, info: BucketInfo): Bucket {
  let bucket = buckets.get(info.key);
  if (bucket === undefined) {
    bucket = new Bucket(info);
    buckets.set(info.key, bucket);
  }
  return bucket;
}
