// 详情页各部分共用的状态：可编辑的属性只取一次，编辑区只展开一个。
import type { Accessor } from "nsh";
import { computed, context } from "nsh";
import type { TaskDto } from "../../shared/protocol";
import { usePageHost } from "../../shell";
import type { Editable } from "./edit";
import type { EditSlot } from "./editing";

export interface TaskScope {
  editable: Editable;
  slot: EditSlot;
}

export const TaskScopeContext = context<TaskScope | null>(null);

export function useTaskScope(): TaskScope {
  const scope = TaskScopeContext();
  if (scope === null) throw new Error("useTaskScope 只能在任务详情里使用");
  return scope;
}

export const sameJson = (left: unknown, right: unknown): boolean => JSON.stringify(left) === JSON.stringify(right);

export type TaskFacts = Omit<TaskDto, "downloadedBytes" | "uploadedBytes" | "seedingTimeSecs" | "sourceBytes">;

/** 任务里不随进度变化的部分：下载中每秒的更新不会让读它的行重算。 */
export function useTaskFacts(taskId: () => string): Accessor<TaskFacts | undefined> {
  const { data } = usePageHost();
  return computed<TaskFacts | undefined>(
    () => {
      const dto = data.task(taskId());
      if (dto === undefined) return undefined;
      const { downloadedBytes, uploadedBytes, seedingTimeSecs, sourceBytes, ...facts } = dto;
      return facts;
    },
    { equals: sameJson },
  );
}
