// 答复引擎的选择请求：每个请求只提交一次，答复后等主机把它移出快照，面板随之关闭。
import { effect, signal, untracked } from "nsh";
import { t } from "../../i18n";
import type { ApplicationErrorCode, SelectionOutcome, SelectionRequestDto } from "../../shared/protocol";
import { hasSelectionDeadline } from "../../shared/protocol";
import { RpcError } from "../../shared/reducer";
import { reasonOf, type SheetControl, toast } from "../../shell";
import { daemonField, hosts, session, task } from "../../store";

/** 已提交、等主机移走的请求。放在模块级：面板关掉再打开也不会重复提交。请求 id 是 UUID，不同主机不会相同。 */
const submitted = signal<ReadonlySet<string>>(new Set());

export const isSubmitted = (requestId: string): boolean => submitted().has(requestId);

/** 请求已在别处答复，或已超时由主机决定。 */
const ANSWERED: readonly ApplicationErrorCode[] = ["conflict", "notFound"];

export interface SubmitResult {
  /** 第一个可以重试的失败原因，没有时为 null。 */
  error: string | null;
  /** 提交之前就已经结束的请求：这次提交对它们没有生效。 */
  gone: readonly SelectionRequestDto[];
}

/** 逐个提交，已提交过的跳过。`goneCodes` 里的错误码表示对象已经不在，不算失败。 */
export async function submit(
  requests: readonly SelectionRequestDto[],
  call: (request: SelectionRequestDto) => Promise<unknown>,
  goneCodes: readonly ApplicationErrorCode[],
): Promise<SubmitResult> {
  const host = untracked(() => hosts.current().name);
  const targets = requests.filter(({ requestId }) => !untracked(submitted).has(requestId));
  submitted.update((ids) => new Set([...ids, ...targets.map(({ requestId }) => requestId)]));
  const failed = new Set<string>();
  const gone: SelectionRequestDto[] = [];
  let reason: string | null = null;
  await Promise.all(
    targets.map(async (request) => {
      try {
        await call(request);
      } catch (error) {
        if (error instanceof RpcError && goneCodes.some((code) => error.is(code))) {
          gone.push(request);
          return;
        }
        failed.add(request.requestId);
        reason ??= reasonOf(error, host);
      }
    }),
  );
  if (failed.size > 0) submitted.update((ids) => new Set([...ids].filter((id) => !failed.has(id))));
  return { error: reason, gone };
}

/** 答复请求。已在别处答复或已到时间的，说明实际结果。 */
export async function answer<Request extends SelectionRequestDto>(
  requests: readonly Request[],
  outcomeOf: (request: Request) => SelectionOutcome,
): Promise<SubmitResult> {
  const outcomes = new Map(requests.map((request) => [request.requestId, outcomeOf(request)]));
  const result = await submit(
    requests,
    ({ requestId }) => session.rpc.daemon.selection.resolve({ requestId, outcome: outcomes.get(requestId)! }),
    ANSWERED,
  );
  const [first] = result.gone;
  if (first !== undefined) explainAnswered(first);
  return result;
}

/** 不是在这里答复的：到了时间由主机按默认项继续，否则是在别的设备上选的。 */
function explainAnswered(request: SelectionRequestDto): void {
  const expired = hasSelectionDeadline(request) && request.deadlineUnixMs <= Date.now();
  toast.show({ text: t(expired ? "mobileSelectionAutoApplied" : "mobileSelectionResolvedElsewhere") });
}

/**
 * 面板自己消失时说明原因：在别的设备上选过，或到时间按默认项继续。
 * 返回的控制器代替 `props.sheet` 使用，由它分辨是不是用户关的。
 */
export function explainClosing(sheet: SheetControl, requests: () => readonly SelectionRequestDto[]): SheetControl {
  const hostId = untracked(() => session.hostId());
  let opened = false;
  let dismissed = false;
  effect(() => {
    if (sheet.open) {
      opened = true;
      return;
    }
    if (!opened || dismissed) return;
    opened = false;
    untracked(() => {
      const last = requests();
      const first = last[0];
      if (first === undefined || session.hostId() !== hostId || last.some(({ requestId }) => isSubmitted(requestId))) return;
      // 还在等待：是别的面板占用了位置。任务没了：是用户删的，不用再说。
      const waiting = daemonField("pendingSelections")?.some(({ requestId }) => requestId === first.requestId);
      if (waiting || task(first.taskId) === undefined) return;
      explainAnswered(first);
    });
  });
  return {
    get open() {
      return sheet.open;
    },
    onClose: () => {
      dismissed = true;
      sheet.onClose();
    },
    onExited: sheet.onExited,
  };
}
