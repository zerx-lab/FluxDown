// 历史列表的分组：一个任务或任务组落在哪个标题下。
import { t, translate } from "../i18n";
import type { BucketInfo, CategoryIndex } from "../shared/downloads";
import { categoryLabel, dominantCategory, queueLabelById, STATE_RANK, stateLabel } from "../shared/downloads";
import type { QueueDto } from "../shared/protocol";
import type { DownloadGroupBy } from "./downloadOptions";
import type { Facts, TaskFacts } from "./historyFacts";
import { siteOf, viewOf } from "./historyFacts";

/** 没有归属的一组排在最后。 */
const LAST = Number.MAX_SAFE_INTEGER;

/** 不分组时全部行所在的一组，没有标题。 */
export const UNTITLED: BucketInfo = { key: "", label: "", order: 0 };

interface BucketContext {
  queues: readonly QueueDto[];
  categories: CategoryIndex;
  /** 按完成时间排序时，日期也按完成时间分；没有完成的按创建时间。 */
  byCompletion: boolean;
  now: Date;
}

/** `members` 是任务组里符合筛选的成员，任务为 `null`。 */
export type BucketOf = (facts: Facts, members: readonly TaskFacts[] | null) => BucketInfo;

/** 起点只算一次，之后每个任务只比较数字：逐个构造日期在 10 万任务时要一秒。 */
function dateBuckets(now: Date): (seconds: number) => BucketInfo {
  const startOf = (daysAgo: number): number =>
    new Date(now.getFullYear(), now.getMonth(), now.getDate() - daysAgo).getTime() / 1000;
  const today = startOf(0);
  const yesterday = startOf(1);
  /** 一周从周一开始。 */
  const week = startOf((now.getDay() + 6) % 7);
  const buckets = {
    today: { key: "date:today", label: t("today"), order: 0 },
    yesterday: { key: "date:yesterday", label: t("yesterday"), order: 1 },
    week: { key: "date:this_week", label: t("thisWeek"), order: 2 },
    older: { key: "date:older", label: t("older"), order: 3 },
  };
  return (seconds) => {
    if (seconds >= today) return buckets.today;
    if (seconds >= yesterday) return buckets.yesterday;
    return seconds >= week ? buckets.week : buckets.older;
  };
}

/** 同一组只算一次标题。 */
function remembered(make: (id: string) => BucketInfo): (id: string) => BucketInfo {
  const known = new Map<string, BucketInfo>();
  return (id) => {
    let info = known.get(id);
    if (info === undefined) {
      info = make(id);
      known.set(id, info);
    }
    return info;
  };
}

function categoryBuckets(categories: CategoryIndex): BucketOf {
  const orderOf = (id: string): number => {
    const index = categories.indexOf(id);
    return index < 0 ? LAST : index;
  };
  const infoOf = remembered((id) => {
    const rule = categories.rules[categories.indexOf(id)];
    const label = rule === undefined ? t("categoryOther") : categoryLabel(translate, rule.dto);
    return { key: `type:${id}`, label, order: orderOf(id) };
  });
  return (facts, members) => {
    const views = (members ?? (facts.type === "task" ? [facts] : [])).flatMap((item) => viewOf(item) ?? []);
    return infoOf(dominantCategory(views, (view) => categories.categoryOf(view), orderOf) ?? "");
  };
}

export function bucketsBy(groupBy: DownloadGroupBy, { queues, categories, byCompletion, now }: BucketContext): BucketOf {
  switch (groupBy) {
    case "none":
      return () => UNTITLED;
    case "date": {
      const bucketOf = dateBuckets(now);
      return (facts) =>
        bucketOf(byCompletion && facts.completedAtSecs > 0 ? facts.completedAtSecs : facts.createdAtSecs);
    }
    case "status": {
      const infoOf = (state: Facts["state"]): BucketInfo => ({
        key: `status:${state}`,
        label: stateLabel(translate, state),
        order: STATE_RANK[state],
      });
      return ({ state }) => infoOf(state);
    }
    case "type":
      return categoryBuckets(categories);
    case "queue": {
      const orders = new Map(queues.map((queue, index) => [queue.queueId, index]));
      const remote: BucketInfo = { key: "queue:remote", label: t("remoteTasksGroup"), order: LAST };
      const infoOf = remembered((queueId) => ({
        key: `queue:${queueId}`,
        label: queueLabelById(translate, queues, queueId),
        order: orders.get(queueId) ?? LAST - 1,
      }));
      return (facts) => (facts.type === "task" && facts.remote !== null ? remote : infoOf(facts.queueId));
    }
    case "site": {
      const infoOf = remembered((site) =>
        site === ""
          ? { key: "site:", label: t("categoryOther"), order: 1 }
          : { key: `site:${site}`, label: site, order: 0 },
      );
      return (facts) => infoOf(siteOf(facts));
    }
  }
}
