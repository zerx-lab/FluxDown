// 新建下载面板：输入、识别结果、三个摘要行、更多选项，主按钮固定在底部。
import type { InputRef, JSX } from "nsh";
import { computed, effect, signal, untracked, windowSize } from "nsh";
import { Haptics } from "nsh/mobile";
import { bridge, isCancelled, launch, LOCAL_HOST_ID, native } from "../../bridge";
import { t } from "../../i18n";
import {
  confirm,
  folderName,
  FolderSheet,
  localFolderProblem,
  type NewTaskSource,
  newTaskSources,
  newTaskNotice,
  openInBrowser,
  type PickedFiles,
  reasonOf,
  router,
  settleCapture,
  type Sheet as GlobalSheet,
  type SheetControl,
  type Sheets,
  switchHost,
  toast,
  type ToastOptions,
  useFolderPicker,
} from "../../shell";
import { hosts, prefs, session } from "../../store";
import { logFailure } from "../../store/log";
import { Banner, Button, type ButtonAction, isLargeText, keyboardHeight, Row, Sheet } from "../../ui";
import { ActionBar, ActionNotes, awaitedHost, LaterButton, movesLater, offersAgain } from "./ActionBar";
import {
  acceptBatch,
  batchHoldsPanel,
  BatchNotice,
  batchProgress,
  type BatchLink,
  type BatchOrigin,
  BatchStatus,
  batchShown,
  closeBatch,
  dropAdded,
  hideBatch,
  leaveBatch,
  narrowBatch,
  resumeBatch,
  type Run,
  shownRun,
} from "./batch";
import { CaptureNotes, CaptureSilent, captureContent } from "./capture";
import { highlightCreated } from "./created";
import { dismissUncertain } from "./deliver";
import { claimDraft, dropDraft, isDraftTaken, park, readDraft, releaseDraft, saveDraft, unpark } from "./draft";
import { type FormSeed, useNewTaskForm } from "./form";
import { linkText } from "./formLinks";
import { FolderGuide, needsFolderGuide } from "./guide";
import { type LinkResult, publish, useLateResults } from "./late";
import { InputSection } from "./InputSection";
import { DEFAULT_OPTIONS, type OptionId, optionNames } from "./options/model";
import { OptionsSection } from "./options/OptionsSection";
import { type OwnedOptions, siteKey } from "./options/scoped";
import { SummaryRows } from "./options/SummaryRows";
import { allowed, createdToast, elsewhereToast, keptText, viewAction } from "./outcome";
import { useLinkFiles } from "./linkFiles";
import { isBlocked, optionBlocker, type Remedy, targetBlocker, underwayBlocker } from "./readiness";
import { onlyLinks, recognize } from "./recognize";
import { isInSeries, seriesOf } from "./series";
import { DeliveryNotes } from "./results/DeliveryNotes";
import { useDuplicates } from "./results/duplicates";
import { ResultsSection, UnusedText } from "./results/ResultsSection";
import {
  type Grouped,
  groupReason,
  type How,
  isScheduled,
  type Repick,
  submit,
  submitPicked,
  type Submission,
  takeSubmission,
} from "./submit";

/** 停止改动这么久之后存一次草稿；应用随时可能被系统回收。 */
const DRAFT_DELAY_MS = 800;
/** 窗口至少这么高，半屏才放得下输入框、一条结果和主按钮；矮屏、横屏与大字号一开始就是全高。 */
const MIN_HALF_WINDOW = 740;
const START: How = { later: false, again: false };

/** 外部确认窗提交后这么久没有进展，就可以先关掉。 */
const HOLD_MS = 15_000;
/** 上一次提交有了结果之后，等下载列表的推送到了再核对重复。 */
const LISTED_DELAY_MS = 500;

/** 去处、目录、分类、队列与选项都一样，放在一起不会改变任何一个链接的下载方式。 */
function sameSettings({ seed, lost, capture }: BatchOrigin, now: FormSeed): boolean {
  const settings = ({ destination, saveDir = null, category = null, queueId = null, options, owned = [], recordFlv = false }: FormSeed) =>
    JSON.stringify([destination, saveDir, category, queueId, { ...DEFAULT_OPTIONS, ...options }, owned, recordFlv]);
  return lost.length === 0 && capture === null && settings(seed) === settings(now);
}

/** 提交时的整份表单，只留下 `left`。面板关掉后表单里算出来的值不再更新，只能从提交时取下的那份得出。 */
function narrowed({ origin: { seed }, links }: Submission, left: readonly string[]): FormSeed {
  const kept = links.filter((link) => left.includes(link.url));
  const uses = ({ scope, urls, ranged }: OwnedOptions) => {
    const same = scope === "site" ? siteKey : (url: string) => url;
    const owners = new Set(urls.map(same));
    // 命令里的编号范围改过之后，登记的网址和实际提交的不同。
    const ranges = ranged ? urls.flatMap((url) => seriesOf(url) ?? []) : [];
    return kept.some((link) => owners.has(same(link.url)) || ranges.some((series) => isInSeries(series, link.url)));
  };
  return {
    ...seed,
    text: kept.map(linkText).join("\n"),
    literal: kept.map((link) => link.url),
    removed: [],
    owned: (seed.owned ?? []).filter(uses),
  };
}

export function NewTaskSheet(props: { params: Sheets["newTask"]; sheet: SheetControl }): JSX.Element {
  const params = untracked(() => props.params);
  const capture = params.capture ?? null;
  /** 用户自己打开、没有带内容：恢复草稿。带着内容来的只放这次的，不和草稿混在一起。 */
  const own = capture === null && params.text === undefined && params.paste !== true && params.source === undefined;
  const draft = own ? readDraft() : null;
  const size = untracked(() => (isLargeText() || windowSize().height < MIN_HALF_WINDOW ? "full" : "half"));
  const parked = unpark(params);
  const incoming = capture === null ? null : captureContent(capture);
  const seed = parked?.seed ?? incoming?.seed ?? draft ?? {};

  const active = () => props.sheet.open;
  const form = useNewTaskForm(seed, capture, active);
  if (parked?.keep !== undefined) form.keepOnly(parked.keep);
  /** 内容来自这个批次，还没有重新提交，也没有存进草稿。 */
  let unfinished = parked?.batch ?? null;
  const lost = parked?.lost ?? [];
  // 带来的文字与粘贴一样整理：命令换成链接并取出请求信息，句子里的链接单独成行。
  const given = incoming === null ? params.text : incoming.paste;
  if (parked === null && given) form.paste(given);
  /** 分享的文字里没有用上的部分；链接由外壳取出，表单里看不到原文。 */
  const unused =
    capture === null || given !== null || !capture.text
      ? []
      : recognize({ text: capture.text, literalUrls: new Set() }).issues.filter((issue) => issue.reason === "unused");
  const duplicates = useDuplicates(form, active);
  const files = useLinkFiles(form);
  const restored = signal<{ trimmed: boolean } | null>(draft);
  const optionsOpen = signal(false);
  /** 磁贴没有读到链接时面板是空的，要说明原因。 */
  const hint = signal(capture?.source === "tile" && capture.links.length === 0 && !given ? t("appIncomingTileEmpty") : null);
  /** 建好了，但有一项没有写成；外部确认窗里没有 Toast，要在面板里说完再关。 */
  const notice = signal<string | null>(null);
  /** 上一次的结果可以怎么处理；原因换掉之后就不再适用。 */
  const remedy = signal<{ reason: string; action: ButtonAction; tone: "error" | "info" } | null>(null);
  /** 看过后关掉的说明。 */
  const dismissed = signal<readonly string[]>([]);
  const notices = () =>
    [...(lost.length === 0 ? [] : [t("appBatchLost", { names: optionNames(lost) })]), ...form.notices()].filter(
      (text) => !dismissed().includes(text),
    );
  const folder = useFolderPicker({
    value: () => form.place().saveDir,
    onPick: (path) => form.setPlace({ saveDir: path }),
    host: () => form.target.session(),
    checking: form.checkingFolder,
  });
  /** 等用户选好下载目录之后接着做的提交。 */
  const guiding = signal<How | null>(null);
  let input: InputRef | null = null;
  /** 面板收起之后要做的：高亮新任务，或说明它在哪里。 */
  let announce = () => {};
  /** 批量添加之外还要说的事。 */
  let batchNotice: string | null = null;
  /** 停下正在进行的逐条发送。 */
  let stop = () => {};
  /** 批量添加进行期间，主机已经拒绝、要留在表单里的链接。 */
  let refused: { submission: Submission; left: readonly string[] } | null = null;
  /** 请求已经发出，关掉时不能说成没有送到。 */
  const sent = signal(false);
  /** 确定什么也没有送到。上一次没有得到答复的，可能那时就已经建好。 */
  const unsent = () => !sent() && awaitedHost(form) === null;

  if (own) resumeBatch();
  /** 以前的批次还没有核对完：主机可能一直连不上，先让用户填别的，核对写在横幅里。 */
  const resumed = untracked(shownRun);
  const asideId = own && (resumed?.stage.step === "checking" || resumed?.stage.step === "unknown") ? resumed.id : null;
  const aside = () => {
    const run = asideId === null ? null : shownRun();
    return run?.id === asideId ? run : null;
  };

  // -- 上次提交的结果 --

  /** 这个面板最近一次提交，以及其中已经有的结果。 */
  let mine: BatchOrigin | null = null;
  let settled: readonly LinkResult[] = [];
  const late = useLateResults(form, {
    given: parked?.late ?? draft?.late ?? [],
    isOwn: (origin) => origin === mine,
    onApplied: () => {
      if (form.isEmpty()) restored.set(null);
    },
  });
  const readsClipboard =
    own && draft === null && launch.platform === "android" && untracked(() => prefs.get("mobile.clipboard_on_new", false));

  // -- 草稿 --

  /** 带内容打开的面板不动用户原来的草稿；没有草稿时才替它留一份。 */
  const keepsDraft = own || (capture === null && readDraft() === null);
  let submitted = false;
  /** 没有回音的链接不在输入框里，也算内容。 */
  const hasContent = () => untracked(() => !form.isEmpty() || form.uncertain().length > 0);
  const content = () => (hasContent() ? JSON.stringify(form.snapshot()) : "");
  /** 表单里还没有处理的结果，随草稿留着。 */
  const unsettled = () => untracked(() => [...late.pending(), ...(form.busy() ? settled : [])]);
  const draftContent = () => {
    const now = content();
    const rest = unsettled();
    return now === "" || rest.length === 0 ? now : now + JSON.stringify(rest);
  };
  /** 带来的内容；用户改过之后关掉才值得说。放回来的内容再关一次照样要说。 */
  let pristine = parked === null ? content() : "";
  /** 关掉之后还会自己回来，或已经说过怎么回来。 */
  let returning = false;
  const me = {};
  if (keepsDraft) claimDraft(me, draft === null ? "" : draftContent());
  const keepDraft = () => {
    if (keepsDraft && !submitted) saveDraft(me, draftContent(), form.snapshot(), unsettled());
  };
  effect(() => {
    late.pending();
    form.links();
    form.recordFlv();
    form.files();
    form.text();
    form.options();
    form.place();
    form.destination();
    form.delivered();
    form.uncertain();
    const timer = setTimeout(keepDraft, DRAFT_DELAY_MS);
    return () => clearTimeout(timer);
  });

  let opened = false;
  effect(() => {
    const open = active();
    if (open === opened) return;
    opened = open;
    untracked(open ? start : leave);
  });

  // -- 剪贴板与其他来源 --

  const leave = () => {
    // 查到一半关掉：迟到的结果不再建任务。
    const wasLooking = files.cancel();
    keepDraft();
    releaseDraft(me);
    late.stop();
    const alone = launch.surface === "capture";
    if (submitted) {
      if (capture !== null && untracked(batchHoldsPanel)) settleCapture(capture.id, "uncertain");
      if (!alone) reportRefused();
      return;
    }
    if (untracked(form.busy)) {
      // 批次可能刚开始、还没有显示出来：结果改用提示说，不占用后来打开的面板。
      leaveBatch();
      // 还没有结果就先关了面板：外壳留着种子文件，没有成功时还能再提交。
      // 确认窗关掉后界面随之结束，只能由外壳说明可能已经送到。
      const nothingSent = untracked(unsent);
      if (capture !== null) settleCapture(capture.id, alone && !nothingSent ? "uncertain" : "failed");
      // 窗口里写着关掉就不会下载。
      if (alone && nothingSent) stop();
      return;
    }
    // 外部确认窗里没有提示条。
    if (returning || alone) return;
    // 按过下载，要说明没有开始。
    if (wasLooking) {
      offerBack(t("appNewClosed"));
      return;
    }
    if (keepsDraft) return;
    const now = content();
    if (now !== "" && now !== pristine) offerBack(t("appNewClosed"));
  };
  const offerBack = (text: string) => {
    const again = comeBack();
    toast.show({ text, action: { label: t("appNewRestore"), onPress: () => router.present(again) } });
  };
  const settleBatch = () => {
    if (unfinished !== null) closeBatch(unfinished);
    unfinished = null;
  };
  const start = () => {
    if (unfinished !== null && keepsDraft) {
      keepDraft();
      settleBatch();
    }
    const source = newTaskSources().find((item) => item.id === params.source);
    if (params.paste) void pasteAndStart();
    else if (source !== undefined) void pick(source);
    else if (readsClipboard) void fillFromClipboard();
  };
  /** 整段放进来：立即核对重复，免得主按钮过一会儿才改口。 */
  const fill = (text: string) => {
    // 读剪贴板期间已经提交，这时放进来的不会一起提交。
    if (untracked(form.busy)) return;
    form.paste(text);
    duplicates.refresh();
  };
  const paste = async () => {
    hint.set(null);
    try {
      const { text } = await native.clipboard.read();
      if (text === null || text.trim() === "") hint.set(t("mobileClipboardEmpty"));
      else fill(text);
    } catch (error) {
      if (!isCancelled(error)) hint.set(reasonOf(error));
    }
  };
  /** 正好一个认得出、没下过的链接时直接开始；其余情况填进来，让用户看过再定。 */
  const pasteAndStart = async () => {
    await paste();
    pristine = content();
    if (untracked(form.links).length === 1 && untracked(form.issues).length === 0) await send(START);
  };
  /** 用户没有要求读剪贴板：普通文字与读取失败都不提示。 */
  const fillFromClipboard = async () => {
    const text = await native.clipboard.read().then(
      (clip) => clip.text ?? "",
      () => "",
    );
    if (untracked(form.text) === "" && onlyLinks(text)) fill(text);
    else input?.focus();
  };
  const pick = async (source: NewTaskSource) => {
    form.failure.set(null);
    try {
      const items = await source.pick();
      if (items.length > 0) form.addFiles(source.id, items);
    } catch (error) {
      if (!isCancelled(error)) form.failure.set(reasonOf(error));
    }
  };
  /** 没有回音的文件不能原样重发：换成重新选的。没有选时原来的还留着。 */
  const pickAgain = async ({ source, keys }: Repick) => {
    try {
      const items = await source.pick();
      if (items.length === 0) return;
      form.removeFiles(keys);
      form.addFiles(source.id, items);
    } catch (error) {
      if (!isCancelled(error)) form.failure.set(reasonOf(error));
    }
  };

  // -- 提交 --

  const fail = (reason: string, action: ButtonAction, tone: "error" | "info" = "error") => {
    form.failure.set(reason);
    remedy.set({ reason, action, tone });
  };
  const changeFolder: ButtonAction = { label: t("appNewChangeFolder"), onPress: folder.open };
  effect(() => {
    // 换的目录也写不进去：原因写在同一处，还能再换。
    const problem = folder.error();
    if (problem !== null) untracked(() => fail(problem, changeFolder));
  });
  const remedyNow = () => {
    const current = remedy();
    return current !== null && current.reason === form.failure() ? current : null;
  };
  /** 本机目录写不进去时先说，不建一个注定失败的任务。查不出来时照常提交，由主机判断。 */
  const writable = async ({ destination, place }: Submission): Promise<boolean> => {
    if (destination.kind !== "host" || destination.hostId !== LOCAL_HOST_ID || place.saveDir === "") return true;
    const problem = await localFolderProblem(place.saveDir).catch((error: unknown) => {
      logFailure(bridge, "files.checkDirectory", error);
      return null;
    });
    if (problem === null) return true;
    fail(problem, changeFolder);
    return false;
  };
  /** `checked`：已经查过、按单个文件建的那份内容。 */
  const send = async (how: How, checked?: string) => {
    // 连按两次时第二次什么也不做。
    if (untracked(form.busy) || untracked(files.checking) !== null || untracked(() => isBlocked(form))) return;
    const problem = untracked(() => optionBlocker(form));
    if (problem !== null) {
      optionsOpen.set(true);
      form.failure.set(problem);
      return;
    }
    if (untracked(() => needsFolderGuide(form))) {
      guiding.set(how);
      return;
    }
    // 从这里起只用取下来的这一份：等确认、等主机期间，界面上的改动不会混进来。
    const submission = takeSubmission(form, how);
    if (submission === null) return;
    const query = files.query();
    if (query !== null && query !== checked) {
      // 查的时候表单还能改：重新取一份，目录、队列等按现在的。
      if ((await files.look(query, submission.groups[0]![0]!.request)) === "single") await send(how, query);
      return;
    }
    // 提交之后表单会变，先记下要说的话。
    const elsewhere = untracked(() => elsewhereToast(form));
    sent.set(false);
    form.busy.set(true);
    form.failure.set(null);
    try {
      if ((await allowed(form)) && (await writable(submission))) await deliver(submission, elsewhere);
    } finally {
      form.busy.set(false);
    }
  };
  const deliver = async (submission: Submission, elsewhere: ToastOptions | null) => {
    const { destination, how, origin } = submission;
    const abort = new AbortController();
    stop = () => abort.abort();
    mine = origin;
    settled = [];
    /** 后来打开的面板已经说明了的链接。 */
    const told = new Set<string>();
    const outcome = await submit(form, submission, {
      signal: abort.signal,
      isOpen: () => untracked(active),
      onSending: () => sent.set(true),
      onResult: (result) => {
        settled = [...settled, result];
        if (destination.kind === "host") dropAdded(destination.hostId, result.added);
        for (const url of publish(result, origin)) told.add(url);
      },
    });
    // 主机很久不回应时用户可以先关掉面板，结果用提示说。
    const gone = !untracked(active);
    if (outcome.kind === "recording-uncertain") {
      settleSubmitted(gone);
      announce = () => toast.show({ tone: "warning", text: t("recordHttpFlvReceiptLost") });
      if (gone) announce(); else props.sheet.onClose();
      return;
    }
    if (outcome.kind === "listed") {
      duplicates.refresh();
      if (gone) {
        form.failure.set(t("appNewKnownTitle"));
        reportKept(submission, submission.links.map((link) => link.url), told);
      }
      return;
    }
    if (outcome.kind === "finished" && !gone) {
      const again: ButtonAction = { label: t("appNewAgain"), onPress: () => void send({ later: how.later, again: true }) };
      fail(outcome.text, again, "info");
      return;
    }
    const repick = outcome.kind === "kept" || outcome.kind === "running" ? outcome.repick : undefined;
    const reason = untracked(form.failure);
    if (repick !== undefined && reason !== null) fail(reason, { label: t("appNewRepick"), onPress: () => void pickAgain(repick) });
    if (outcome.kind === "kept") {
      if (unfinished !== null) narrowBatch(unfinished, outcome.left);
      // 用户自己停下的不算出错。
      if (!abort.signal.aborted) void Haptics.notification("error");
      if (gone) reportKept(submission, outcome.left, told);
      return;
    }
    settleSubmitted(gone);
    if (outcome.kind === "running") {
      const { notice: text, left } = outcome;
      batchNotice = text;
      refused = { submission, left };
      if (text !== null) announce = () => toast.show({ tone: "warning", text });
      if (gone) {
        announce();
        reportRefused();
      }
      return;
    }
    if (outcome.kind === "finished") {
      toast.show({ text: outcome.text, action: elsewhere === null ? viewAction([outcome.taskId]) : elsewhere.action });
      return;
    }
    complete(outcome, how, elsewhere);
  };
  /** 内容已经交出去：草稿与批次清掉，关闭时不再提示。 */
  const settleSubmitted = (gone: boolean) => {
    submitted = true;
    settleBatch();
    restored.set(null);
    if (keepsDraft) dropDraft(me);
    if (capture !== null && !gone) settleCapture(capture.id, "created");
  };
  /** 全部建好了：收起面板，高亮新任务或说明它在哪里。面板已经关掉时直接说。 */
  const complete = ({ taskIds, notice: text, startAt }: Grouped, how: How, elsewhere: ToastOptions | null) => {
    const gone = !untracked(active);
    void Haptics.notification("success");
    if (text !== null && launch.surface === "capture") {
      notice.set(text);
      return;
    }
    // 任务在别的主机上时，这里打不开它。
    const said: ToastOptions | null =
      text === null ? elsewhere : { tone: "warning", text, action: elsewhere === null ? viewAction(taskIds) : elsewhere.action };
    announce = () => {
      if (elsewhere === null) highlightCreated(taskIds);
      const message = said ?? createdToast(taskIds, { later: how.later, startAt });
      if (message !== null) toast.show(message);
    };
    if (gone) announce();
    else props.sheet.onClose();
  };
  /** 挑好的一批文件：按表单现在的去处建成一组。 */
  const createPicked = async (picked: PickedFiles, later: boolean) => {
    if (untracked(form.busy)) return;
    const how: How = { later, again: false };
    const submission = takeSubmission(form, how);
    if (submission === null || submission.destination.kind !== "host") return;
    const { hostId } = submission.destination;
    const elsewhere = untracked(() => elsewhereToast(form));
    sent.set(false);
    form.busy.set(true);
    form.failure.set(null);
    files.error.set(null);
    try {
      if (!(await allowed(form)) || !(await writable(submission))) {
        // 原因写在表单里，挑选面板让开。
        if (untracked(form.failure) !== null) files.open.set(false);
        return;
      }
      sent.set(true);
      const made = await submitPicked(submission, picked);
      settleSubmitted(!untracked(active));
      files.open.set(false);
      complete(made, how, elsewhere);
    } catch (error) {
      const reason = groupReason(error, hostId);
      void Haptics.notification("error");
      if (untracked(active)) files.error.set(reason);
      else {
        form.failure.set(reason);
        reportKept(submission, submission.links.map((link) => link.url));
      }
    } finally {
      form.busy.set(false);
    }
  };
  /** 挑选面板里现在不能提交的原因。 */
  const pickingBlocked = (): string | null =>
    targetBlocker(form)?.text ?? (form.target.data()?.readonly() === false ? null : t("mobileHostConnStale"));
  /** 这个链接填过、按一批文件下载时带不上的项。 */
  const pickingIgnored = (): string => {
    const [only] = form.links();
    if (only === undefined) return "";
    const { checksum, user } = form.optionsOf(only.url);
    const ids: OptionId[] = [];
    if (checksum.trim() !== "" || only.checksum !== "") ids.push("checksum");
    if (user.trim() !== "") ids.push("auth");
    return optionNames(ids);
  };
  /**
   * 面板关掉之后才知道没有成功：内容还在，点「查看」接着处理。`all` 是还没有交出去的链接，
   * 其中 `told` 已经写在后来打开的面板里，留在那里处理，不再给一份。
   */
  const reportKept = (submission: Submission, all: readonly string[], told: ReadonlySet<string> = new Set()) => {
    const left = all.filter((url) => !told.has(url));
    const seed: FormSeed = {
      ...narrowed(submission, left),
      files: untracked(form.files),
      delivered: untracked(form.delivered),
      uncertain: untracked(form.uncertain).filter((item) => !told.has(item.key)),
    };
    const again = left.length + (seed.files?.length ?? 0) + (seed.uncertain?.length ?? 0) > 0;
    if (!again && told.size > 0) return;
    if (keepsDraft) saveDraft(me, again ? JSON.stringify(seed) : "", seed);
    const sheet = again ? comeBack(seed) : null;
    // 提示在别的面板关掉之后才显示，那时草稿可能已经换成别的内容，所以点的时候再定怎么打开。
    const view = (parkedSheet: GlobalSheet) => router.present(comeBack(seed, unpark(parkedSheet)?.late));
    toast.show({
      tone: "error",
      text: keptText(form, submission.destination, left, seed.uncertain),
      ...(sheet === null ? {} : { action: { label: t("appView"), onPress: () => view(sheet) } }),
    });
  };
  /** 面板关掉时批量添加还在继续：主机已经拒绝的链接、没有成功的文件不在批次里，单独说。 */
  const reportRefused = () => {
    if (refused === null) return;
    const { submission, left } = refused;
    refused = null;
    if (left.length === 0 && untracked(form.files).length === 0) return;
    submitted = false;
    reportKept(submission, left);
  };
  /** 从批量添加回到表单：从这个面板提交的只留下 `left`，去处与选项都还在。 */
  const backToForm = (left: readonly BatchLink[] = []) => {
    // 一起提交的文件没有成功时，原因还要看得到。
    const reason = untracked(form.failure);
    if (submitted) {
      form.keepOnly([...left.map((item) => item.key), ...(refused?.left ?? [])]);
      refused = null;
      // 批次还在继续时，接着填的内容不再是那次提交的。
      mine = null;
      // 都处理完了：接着填的是另一次下载，不带上一次的 Cookie 与请求头。
      if (untracked(() => form.isEmpty())) form.clear();
    } else form.putBack(left);
    form.failure.set(reason);
    submitted = false;
    keepDraft();
  };
  /** 以前的批次没有添加的：去处与选项同现在一样就接在后面；不一样时由用户定，不悄悄改投。 */
  const takeBack = async (run: Run) => {
    if (!submitted) {
      if (untracked(() => form.isEmpty())) {
        reopen(run);
        return;
      }
      if (!sameSettings(run.origin, form.snapshot())) {
        const place = [untracked(() => hosts.name(run.hostId)), folderName(run.origin.seed.saveDir ?? "")].filter(Boolean).join(" · ");
        const choice = await confirm({
          title: t("appBatchMergeTitle"),
          message: t("appBatchMergeMessage", { place }),
          actions: [
            { id: "apart", label: t("appBatchApart") },
            { id: "merge", label: t("appBatchMerge") },
          ],
        });
        if (choice === "apart") reopen(run);
        if (choice !== "merge") return;
      }
    }
    closeBatch(run);
    backToForm(run.links);
  };
  /** 单独打开原来那份表单，只留没有添加的链接；这个面板里的内容留在草稿。 */
  const reopen = (run: Run) => {
    const { links, origin } = run;
    const content = origin.capture === null ? { text: links.map((item) => item.link).join("\n") } : { capture: origin.capture };
    returning = true;
    acceptBatch(run);
    hideBatch();
    router.present(
      park({ name: "newTask", ...content }, { seed: origin.seed, keep: links.map((item) => item.key), lost: origin.lost, batch: run }),
    );
    props.sheet.onClose();
  };
  /** 批量添加之外还有没成功的链接或文件：留在表单里接着处理。 */
  const keepsRest = (): boolean => {
    if (untracked(form.files).length === 0 && (refused?.left ?? []).length === 0) return false;
    backToForm();
    return true;
  };
  const batchDone = () => {
    // 看的是以前的批次，表单里另有内容：只收起结果，面板留着。
    if (!submitted) {
      if (hasContent()) leaveBatch();
      else props.sheet.onClose();
      return;
    }
    if (keepsRest()) leaveBatch();
    else if (batchNotice !== null && launch.surface === "capture") {
      leaveBatch();
      notice.set(batchNotice);
    } else props.sheet.onClose();
  };
  /** 它一出现就可能已经全部成功，所以等这次提交收尾之后再换上。 */
  const showsBatch = () => batchShown() && !form.busy() && aside() === null;

  /** 再打开一次时内容原样还在，包括不进草稿的 Cookie 与密码。草稿里已经是别的内容时带文字打开，不动那份草稿。 */
  const comeBack = (seed = form.snapshot(), late?: readonly LinkResult[]): GlobalSheet => {
    const content = capture !== null ? { capture } : own && !isDraftTaken(me) ? {} : { text: seed.text ?? "" };
    return park({ name: "newTask", ...content }, { seed, lost, batch: unfinished, ...(late === undefined ? {} : { late }) });
  };
  /** 全局面板一次只显示一个：排好队再关掉这一个，处理完主机的问题会回到新建下载。 */
  const leaveFor = (sheet: GlobalSheet) => {
    returning = true;
    router.present(sheet);
    router.present(comeBack());
    props.sheet.onClose();
  };
  /** 设置页在面板后面：收起面板再打开，提示条里能回来接着填。 */
  const leaveForSettings = async ({ hostId, page, focus }: Extract<Remedy, { kind: "settings" }>) => {
    if (hostId !== untracked(() => session.hostId()) && !(await switchHost(hostId))) return;
    returning = true;
    offerBack(t("appNewKeptAside"));
    props.sheet.onClose();
    router.open({ name: "settings", page, focus });
  };
  /** 链接交给内置浏览器：表单里不再留它，先收起面板，免得盖住网页。 */
  const browse = (url: string) => {
    form.remove([url]);
    props.sheet.onClose();
    openInBrowser(url);
  };
  const HostNotice = newTaskNotice();
  /** 任务要建在哪台主机上；发给只收链接的设备时为 null。 */
  const taskHost = (): string | null => {
    const destination = form.destination();
    return destination.kind === "host" ? destination.hostId : null;
  };
  const openHostSettings = (page: string) => {
    const hostId = untracked(taskHost);
    if (hostId !== null) void leaveForSettings({ kind: "settings", hostId, page });
  };
  const showTask = (taskId: string) => {
    props.sheet.onClose();
    router.open({ name: "task", taskId }, "downloads");
  };
  const clear = () => {
    form.clear();
    form.stopped.set(false);
    dismissUncertain(form);
    // 只剩要重新选择的文件、没有回音的链接时表单本来就是空的，不会自己清掉草稿。
    if (keepsDraft) dropDraft(me);
    restored.set(null);
    hint.set(null);
    input?.focus();
  };

  /** 键盘弹出后剩下的高度先给输入框，说明随内容滚动。 */
  const typing = () => keyboardHeight() > 0;
  const notes = () => (
    <ActionNotes
      form={form}
      duplicates={duplicates}
      remedy={remedyNow()}
      overdue={overdue()}
      unsent={unsent()}
      checking={files.checking()}
      onLeave={capture === null ? leaveFor : undefined}
      onSettings={capture === null ? (target) => void leaveForSettings(target) : undefined}
      onShowTask={launch.surface === "capture" ? undefined : showTask}
    />
  );
  // 重复时主按钮写的就是「再下载一份」。
  const go = (later: boolean) => void send({ later, again: untracked(() => offersAgain(form, duplicates)) });
  const footer = () => {
    if (showsBatch()) return undefined;
    if (notice() !== null) return <Button block label={t("close")} onPress={props.sheet.onClose} testID="new-close" />;
    return (
      <>
        <If when={!typing()}>{notes()}</If>
        <ActionBar
          form={form}
          duplicates={duplicates}
          onStart={() => go(false)}
          onLater={() => go(true)}
          onPasteAndStart={() => void pasteAndStart()}
          onStop={() => stop()}
          checking={files.checking() !== null}
          onCancelCheck={() => void files.cancel()}
        />
      </>
    );
  };
  /** 外部确认窗在等的事，有进展就会变；空串为没有在等。 */
  const waiting = computed(() => {
    if (launch.surface !== "capture") return "";
    return batchHoldsPanel() ? batchProgress() || "batch" : form.busy() ? "request" : "";
  });
  const overdue = signal(false);
  effect(() => {
    const current = waiting();
    overdue.set(false);
    if (current === "") return;
    const timer = setTimeout(() => overdue.set(true), HOLD_MS);
    return () => clearTimeout(timer);
  });
  /**
   * 外部确认窗关掉后界面随之结束，原因和内容都会丢，所以先等结果。主机一直不回应时不能把用户困在这里：
   * 请求编号和批次都存在本机，之后还能问清。
   */
  const holds = () => form.sending() !== null || (waiting() !== "" && !overdue());

  /** 这里的链接正由关掉的那个面板提交；有结果之后，它可能已经在下载列表里。 */
  const underway = computed(() => underwayBlocker(form) !== null);
  let wasUnderway = false;
  effect(() => {
    const before = wasUnderway;
    wasUnderway = underway();
    if (!before || wasUnderway) return;
    const timer = setTimeout(duplicates.refresh, LISTED_DELAY_MS);
    return () => clearTimeout(timer);
  });

  return (
    <Sheet
      open={props.sheet.open}
      onClose={props.sheet.onClose}
      onExited={() => {
        announce();
        props.sheet.onExited();
      }}
      title={t("newDownload")}
      size={size}
      dismissible={!holds()}
      footer={footer()}
      testID="new-task-sheet"
    >
      <If when={notice()}>{(text) => <Banner tone="warning" title={t("appNewCreatedPartly")} message={text()} />}</If>
      <If when={showsBatch()}>
        <BatchStatus onReturn={(run) => void takeBack(run)} onLeave={backToForm} onDone={batchDone} overdue={overdue()} />
      </If>
      <If when={!showsBatch() && notice() === null}>
        <If when={aside()}>{(run) => <BatchNotice run={run()} busy={form.busy()} onReturn={(current) => void takeBack(current)} />}</If>
        <If when={capture}>{(request) => <CaptureNotes request={request()} form={form} />}</If>
        <InputSection
          form={form}
          autoFocus={own && draft === null && !readsClipboard}
          hint={hint()}
          restored={restored()}
          input={(ref) => {
            input = ref;
          }}
          onEdit={() => hint.set(null)}
          onPaste={(text) => {
            hint.set(null);
            fill(text);
          }}
          onClear={clear}
          onPick={(source) => void pick(source)}
        />
        <If when={capture === null && (form.recordFlv() || (form.isEmpty() && form.destination().kind === "host"))}>
          <Row title={t("recordHttpFlv")} description={t("recordHttpFlvHint")} disabled={form.busy() || !form.isEmpty()} testID="new-record-flv" toggle={{
            checked: form.recordFlv(),
            onChange: (on) => {
              form.recordFlv.set(on);
              // 录制建好即开始，之后不接受修改：先填的计划时间与限速不能留下。
              if (on) form.setOptions({ startAt: 0, limitBps: 0 });
            },
          }} />
        </If>
        <If when={typing()}>{notes()}</If>
        <If when={movesLater() && files.checking() === null}>
          <LaterButton form={form} onLater={() => go(true)} />
        </If>
        <If when={notices().length > 0}>
          <Banner
            tone="info"
            title={t("appNewNoticeTitle")}
            message={notices().join("\n")}
            onClose={() => dismissed.set([...untracked(dismissed), ...untracked(notices)])}
          />
        </If>
        <If when={late.notes().length > 0}>
          <Banner tone="success" title={t("appNewLateTitle")} message={late.notes().join("\n")} onClose={late.dismiss} />
        </If>
        <DeliveryNotes form={form} />
        {HostNotice === undefined ? null : (
          <HostNotice
            hostId={taskHost()}
            data={taskHost() === null ? null : form.target.data()}
            separateAudio={form.links().some((link) => link.audioUrl !== null)}
            openSettings={launch.surface === "capture" ? undefined : openHostSettings}
          />
        )}
        <UnusedText issues={unused} />
        <ResultsSection form={form} duplicates={duplicates} onBrowse={launch.surface === "capture" ? undefined : browse} />
        <SummaryRows form={form} />
        <If when={form.destination().kind === "host" && form.links().length > 0}>
          <OptionsSection form={form} open={optionsOpen} />
        </If>
        {/* 只影响以后的下载，排在这一次要看的内容后面。 */}
        <If when={capture}>{(request) => <CaptureSilent request={request()} />}</If>
      </If>
      <FolderGuide
        open={guiding() !== null}
        form={form}
        onDone={() => {
          const how = untracked(guiding);
          guiding.set(null);
          if (how !== null) void send(how);
        }}
        onCancel={() => guiding.set(null)}
      />
      <FolderSheet picker={folder} />
      <If when={files.found()}>
        {(found) => {
          const Picker = found().picker;
          return (
            <Picker
              open={files.open() && props.sheet.open}
              onClose={() => files.open.set(false)}
              onExited={() => files.found.set(null)}
              busy={form.busy()}
              blocked={pickingBlocked()}
              error={files.error()}
              scheduled={isScheduled(form.options())}
              ignored={pickingIgnored()}
              onConfirm={(picked, later) => void createPicked(picked, later)}
            />
          );
        }}
      </If>
    </Sheet>
  );
}
