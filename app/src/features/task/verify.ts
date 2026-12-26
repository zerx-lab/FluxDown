// 补填期望哈希并核对。主机每次都重新读完整个文件；协议不能取消，离开页面后照常进行，
// 所以进行中与结论放在模块里，回来还看得到。期望值不随任务保存。
import { signal, untracked } from "nsh";
import { type MessageKey, translate } from "../../i18n";
import { expectedHashLength, isExpectedHash } from "../../shared/files";
import { mapEngineError } from "../../shared/downloads";
import { HASH_ALGORITHMS, type TaskDto, type TaskHashResult } from "../../shared/protocol";
import { RpcError } from "../../shared/reducer";
import { rpcErrorKind } from "../../shared/settings";
import { type PageHost, reasonOf } from "../../shell";

export type HashAlgorithm = (typeof HASH_ALGORITHMS)[number];

export type Check =
  | { kind: "running"; algorithm: HashAlgorithm }
  | { kind: "done"; result: TaskHashResult; expected: string | null }
  /** 核对途中断线：主机可能已经算完，但结论没有传回来。 */
  | { kind: "lost" }
  | { kind: "failed"; reason: string };

const checks = signal<ReadonlyMap<string, Check>>(new Map());

/** 重新下载后完成时间会变，旧结论随之失效。 */
type Subject = Pick<TaskDto, "taskId" | "completedAt">;
const keyOf = ({ hostId }: PageHost, { taskId, completedAt }: Subject): string => `${hostId}/${taskId}/${completedAt}`;

export const checkOf = (host: PageHost, subject: Subject): Check | undefined => checks().get(keyOf(host, subject));

function put(key: string, check: Check): void {
  checks.set(new Map(untracked(checks)).set(key, check));
}

const HASH_ERRORS: Readonly<Record<string, MessageKey>> = {
  "single existing file": "appHashNotEligible",
  "already being computed": "appHashBusy",
  "changed while the file": "appHashFileChanged",
  "not-found": "mobileTaskGone",
};

/** `expected` 为 null 时只计算，不下结论。 */
export async function runCheck(host: PageHost, subject: Subject, algorithm: HashAlgorithm, expected: string | null): Promise<void> {
  const key = keyOf(host, subject);
  if (untracked(checks).get(key)?.kind === "running") return;
  put(key, { kind: "running", algorithm });
  try {
    const result = await host.rpc.daemon.task.hash({
      taskId: subject.taskId,
      algorithm,
      ...(expected === null ? {} : { expectedHex: expected }),
    });
    put(key, { kind: "done", result, expected });
  } catch (error) {
    const known = mapEngineError(error, HASH_ERRORS);
    if (known !== null) put(key, { kind: "failed", reason: translate(known) });
    else if (error instanceof RpcError && rpcErrorKind(error) === "disconnected") put(key, { kind: "lost" });
    else put(key, { kind: "failed", reason: reasonOf(error, untracked(host.name)) });
  }
}

export interface Expected {
  algorithm: HashAlgorithm;
  hex: string;
  /** 算法由内容认出，不是选的；此时换别的算法没有意义。 */
  detected: boolean;
}

/** `sha256` 与 `SHA-256` 都认。 */
const NAMES = HASH_ALGORITHMS.map((algorithm) => algorithm.replace(/^sha/, "sha-?")).join("|");
const PREFIX = new RegExp(`^(${NAMES})\\s*[:=]\\s*`, "i");
/** `SHA256 (file.iso) = ab12…`，BSD 与 macOS 校验工具的写法。 */
const TAGGED = new RegExp(`^(${NAMES})\\s*\\(.*\\)\\s*=\\s*`, "i");

const byLength = (hex: string): HashAlgorithm | undefined => HASH_ALGORITHMS.find((algorithm) => isExpectedHash(algorithm, hex));

/** 整理粘贴的内容：去掉空白、算法前缀与校验文件里跟在后面的文件名；认得出算法时一并选上。 */
export function parseExpected(text: string, current: HashAlgorithm): Expected {
  const line = text.trim().split(/\r?\n/, 1)[0]!;
  const prefix = TAGGED.exec(line) ?? PREFIX.exec(line);
  const hex = (prefix === null ? line : line.slice(prefix[0].length)).trim().split(/\s+/, 1)[0]!;
  const named = prefix?.[1]?.toLowerCase().replace("-", "") as HashAlgorithm | undefined;
  const found = named ?? byLength(hex);
  return { algorithm: found ?? current, hex, detected: found !== undefined };
}

export const validExpected = ({ algorithm, hex }: Pick<Expected, "algorithm" | "hex">): boolean => isExpectedHash(algorithm, hex);
export const lengthOf = (algorithm: HashAlgorithm): number => expectedHashLength(algorithm);
