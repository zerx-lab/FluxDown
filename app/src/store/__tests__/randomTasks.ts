// 随机任务与列表的文本形式，用来和另一种算法的结果对照。
import { sampleTask } from "../../bridge/fake/samples";
import type { TaskDto } from "../../shared/protocol";
import type { HistoryList } from "../historyList";

/** 给出 0 到 `sides - 1` 的整数。 */
export type Roll = (sides: number) => number;

/** 固定种子的随机数，失败可以重现。 */
export function dice(seed: number): Roll {
  let state = seed;
  return (sides) => {
    state = (state * 1103515245 + 12345) % 2147483648;
    return Math.floor((state / 2147483648) * sides);
  };
}

const NAMES = ["b10.zip", "B2.zip", "a.mp4", "报告.pdf", "photo.JPG", "readme", "song.flac"];

export function randomTask(index: number, roll: Roll, change: Partial<TaskDto> = {}): TaskDto {
  const status = roll(6);
  return sampleTask({
    taskId: `t${index}`,
    fileName: `${roll(3)}-${NAMES[roll(NAMES.length)]}`,
    url: `https://site${roll(4)}.example/${index}`,
    status,
    seedingStatus: status === 3 ? roll(3) : 0,
    totalBytes: roll(5) * 1000,
    createdAt: String(1000 + roll(40)),
    completedAt: status === 3 ? String(roll(4) === 0 ? 0 : 2000 + roll(40)) : "",
    queueOrder: index,
    queueId: roll(3) === 0 ? "q1" : "",
    groupId: ["g1", "g2", "gone", "", "", ""][roll(6)],
    ...change,
  });
}

/** 每行一个字符串：标题带数量，任务组带成员。 */
export const outline = (list: HistoryList): string[] =>
  [...list].map((row) => {
    if (row.type === "bucket") return `# ${row.key} ${row.count}`;
    return row.type === "group" ? `${row.key} ${row.orderedKeys().join()}` : row.key;
  });
