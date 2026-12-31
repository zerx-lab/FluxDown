// 新建下载的表单：输入、识别结果、去处与选项。面板各部分、外部唤起与提交都只读写这里。
import type { Accessor, Signal } from "nsh";
import { batch, computed, signal, untracked } from "nsh";
import { type CaptureRequest, LOCAL_HOST_ID } from "../../bridge";
import { type CategoryPickMode, eligibleRoute, matchedCategory, modeDir, routeSaveDir } from "../../shared/files";
import { isHttpUrl, recordingFileName } from "../../shared/links";
import type { CategoryRouteDto, LinkProbeResult } from "../../shared/protocol";
import type { NewTaskItem } from "../../shell";
import { t } from "../../i18n";
import { hosts, session } from "../../store";
import { type HostLink, useHostLink } from "../devices/link";
import { usePhone } from "../devices/phone";
import { useThisPhone } from "../devices/thisPhone";
import { type HostDefaults, hostDefaults } from "./defaults";
import { type Destination, destinationValues, type DeviceTarget, findDestination, findMachine, knownMachines, type Sender } from "./destinations";
import { type FormLinks, type LinkSeed, useFormLinks } from "./formLinks";
import { isWebPage, type Lookup, probedFile, useLookup } from "./lookups";
import { afterCreation, changedOptions, hasRequestContext, type OptionId, type Options } from "./options/model";
import { type OwnedOptions, useScopedOptions } from "./options/scoped";

/** 链接之外的条目，如本地文件；`source` 是登记的来源 id。 */
export interface FormFile {
  source: string;
  item: NewTaskItem;
}

/** 打开面板时填好的内容：草稿或外部唤起。没有给的项用默认值。 */
export interface FormSeed extends LinkSeed {
  /** 手动直播录制模式；绝不回退普通任务。 */
  recordFlv?: boolean;
  /** 「下载到」：`host:<主机 id>`、`cloud:<设备 id>` 或 `link:<指纹>`；缺省为当前主机。 */
  destination?: readonly string[];
  /** 以下三项属于 `destination`，换了目标就不用。 */
  saveDir?: string | null;
  category?: CategoryPickMode | null;
  queueId?: string | null;
  /** 属于网站或链接的值归打开时就有的链接。 */
  options?: Partial<Options>;
  /** 已经知道归谁的选项。 */
  owned?: readonly OwnedOptions[];
  files?: readonly FormFile[];
  /** 上次选过、现在要重新选择的本地文件名。 */
  missingFiles?: readonly string[];
  /** 文字里可能含有登录信息的部分没有存下来。 */
  textTrimmed?: boolean;
  delivered?: readonly DeliveryRecord[];
  uncertain?: readonly Delivery[];
}

/** 一个链接发给一台设备；`target` 写法同 `FormSeed.destination`。 */
export interface Delivery {
  readonly target: string;
  /** 链接，同 `FormLink.url`。 */
  readonly key: string;
  /** 放回输入框的写法，可能带文件名与校验值。 */
  readonly link: string;
}

/** 已经发给一台设备的链接，含没有回音的；重发时跳过。 */
export interface DeliveryRecord {
  readonly target: string;
  readonly key: string;
}

/** 用户在某个目标上的选择；`null` 为默认。 */
export interface PlaceChoice {
  saveDir: string | null;
  category: CategoryPickMode | null;
  queueId: string | null;
}

export interface Place {
  /** 界面上写的目录；空串为设备自己的默认目录。 */
  saveDir: string;
  /** 目录是用户指定的。 */
  chosen: boolean;
  category: CategoryPickMode;
  /** 指定的分类，或自动分类现在命中的；没有时为 null。 */
  categoryId: string | null;
  queueId: string;
  /** 随请求发出的目录。自动分类时是没有命中分类的去处，由主机按最终文件名改写。 */
  requestDir: string;
  route: CategoryRouteDto | null;
}

export interface NewTaskForm extends FormLinks {
  /** 外部唤起的内容；用户自己打开面板时为 null。 */
  readonly capture: CaptureRequest | null;
  readonly recordFlv: Signal<boolean>;

  /** 只有一个 http(s) 链接时，主机查到的文件名、大小与类型。 */
  readonly probe: Accessor<Lookup<LinkProbeResult>>;

  readonly files: Accessor<readonly FormFile[]>;
  addFiles(source: string, items: readonly NewTaskItem[]): void;
  removeFiles(keys: readonly string[]): void;

  readonly destination: Accessor<Destination>;
  /** 写法同 `FormSeed.destination`；其余输入都不变。 */
  setDestination(values: readonly string[]): void;
  /** 一个写法现在指的去处；那台机器不在名单里时为 null。 */
  find(value: string): Destination | null;
  /** 能接收链接的设备。 */
  readonly devices: Accessor<readonly DeviceTarget[]>;
  /** 能把链接发给设备的主机：这部手机，以及正在管理的另一台主机。 */
  readonly senders: Accessor<readonly [Sender, Sender?]>;
  /** 建任务的主机；下发到设备时是这部手机。 */
  readonly target: HostLink;
  /** 目标主机的默认值；没连上、或下发到设备时为 null。 */
  readonly defaults: Accessor<HostDefaults | null>;
  readonly place: Accessor<Place>;
  setPlace(change: Partial<PlaceChoice>): void;

  /** 面板上显示的值：一个链接时是它实际用的，多个时是全部链接都用的。提交时用 `optionsOf`。 */
  readonly options: Accessor<Options>;
  /** 这个链接实际使用的选项。Cookie 等登录信息只用于原来的网站。 */
  optionsOf(url: string): Options;
  /** 一个链接时改它实际用的值；多个时发给全部。 */
  setOptions(change: Partial<Options>): void;
  /** 改过、但这次不会生效的选项。 */
  ignoredOptions(): readonly OptionId[];
  /** 只用于部分链接的选项，每行一句。 */
  readonly optionLimits: Accessor<readonly string[]>;
  /** 要告诉用户的事，每行一句。 */
  notices(): readonly string[];

  /** 新选的本机目录还在确认能不能写入，`place` 里仍是原来的。 */
  readonly checkingFolder: Signal<boolean>;
  readonly busy: Signal<boolean>;
  /** 提交没有成功的原因，写在主按钮上方；内容改动后清除。 */
  readonly failure: Signal<string | null>;
  /** 正在逐条发给设备，`total` 是设备与链接的组合数；只有一条时为 null。 */
  readonly sending: Signal<{ readonly done: number; readonly total: number } | null>;
  /** 上一次发送被用户停下，没有发出的还在表单里。 */
  readonly stopped: Signal<boolean>;
  /** 发出去了、但不知道有没有送达；已从表单移走，不自动重发。 */
  readonly uncertain: Signal<readonly Delivery[]>;
  /** 已经送达或没有回音的，再发送时跳过。 */
  readonly delivered: Signal<readonly DeliveryRecord[]>;

  isEmpty(): boolean;
  clear(): void;
  /** 现在的全部内容，含 Cookie 与密码；调用时读取。 */
  snapshot(): FormSeed;
}

const NO_CHOICE: PlaceChoice = { saveDir: null, category: null, queueId: null };
const AUTO: CategoryPickMode = { kind: "auto" };
const PROBE_DELAY_MS = 500;
const UNKNOWN: Lookup<LinkProbeResult> = { state: "failed" };

const currentHost = (): readonly string[] => [`host:${untracked(() => session.hostId())}`];

/** 组件体内调用；`active` 为面板打开期间。 */
export function useNewTaskForm(initial: FormSeed, capture: CaptureRequest | null, active: () => boolean): NewTaskForm {
  const recordFlv = signal(capture === null && initial.recordFlv === true);
  const files = signal<readonly FormFile[]>(initial.files ?? []);
  const chosen = signal<readonly string[]>(initial.destination ?? currentHost());
  const choices = signal<Readonly<Record<string, PlaceChoice>>>({
    [placeKey(untracked(chosen))]: {
      saveDir: initial.saveDir ?? null,
      category: initial.category ?? null,
      queueId: initial.queueId ?? null,
    },
  });
  const checkingFolder = signal(false);
  const busy = signal(false);
  const failure = signal<string | null>(null);
  const sending = signal<{ readonly done: number; readonly total: number } | null>(null);
  const stopped = signal(false);
  const uncertain = signal<readonly Delivery[]>(initial.uncertain ?? []);
  const delivered = signal<readonly DeliveryRecord[]>(initial.delivered ?? []);
  const missingFiles = signal<readonly string[]>(initial.missingFiles ?? []);
  const textTrimmed = signal(initial.textTrimmed ?? false);

  const {
    api: linkForm,
    owners,
    clear: clearLinks,
    snapshot: snapshotLinks,
  } = useFormLinks(initial, {
    onChange: () => {
      failure.set(null);
      if (untracked(linkForm.text).trim() === "") textTrimmed.set(false);
    },
    onCommands: (commands) => scoped.addCommands(commands),
  }, recordFlv);
  const { links } = linkForm;
  const scoped = useScopedOptions(initial, owners);
  const { options } = scoped;

  // -- 去处 --

  const phone = usePhone(active);
  const isThisPhone = useThisPhone(phone);
  const current = useHostLink(() => session.hostId(), active);
  const senders = computed<readonly [Sender, Sender?]>(() => {
    const hostId = session.hostId();
    const own: Sender = { hostId: LOCAL_HOST_ID, link: phone };
    return hostId === LOCAL_HOST_ID ? [own] : [own, { hostId, link: current }];
  });
  const machines = computed(() => knownMachines(senders(), isThisPhone));
  const find = (value: string) => findDestination(value, machines);
  const destination = computed<Destination>(() => {
    const values = chosen();
    const [value] = values;
    const found = value !== undefined && values.length === 1 ? find(value) : null;
    if (found !== null) return found;
    if (value === undefined || value.startsWith("host:")) return { kind: "host", hostId: session.hostId() };
    // 名单还没到或设备已经不在时保留原值，由界面说明，不改投别处。
    return { kind: "devices", values: values.map((item) => findMachine(item, machines())?.value ?? item) };
  });
  const otherHost = computed(() => {
    const current = destination();
    return current.kind === "host" && current.hostId !== LOCAL_HOST_ID ? current.hostId : null;
  });
  const other = useHostLink(
    () => otherHost() ?? LOCAL_HOST_ID,
    () => active() && otherHost() !== null,
  );
  const link = () => (otherHost() === null ? phone : other);
  const target: HostLink = {
    session: () => link().session(),
    data: () => link().data(),
    rpc: () => link().rpc(),
    error: () => link().error(),
    retry: () => link().retry(),
  };

  const answer = useLookup(
    () => {
      const [only, ...rest] = links();
      // 探测不带表单内容，答复的不是同一个文件；带音轨的只能查到画面那一份，大小会报错。
      const whole = only !== undefined && rest.length === 0 && only.form === null && only.audioUrl === null;
      return !recordFlv() && active() && whole && isHttpUrl(only.url) && target.rpc() !== null ? only.url : null;
    },
    async (url: string) => {
      const rpc = untracked(() => target.rpc());
      if (rpc === null) throw new Error("host is not connected");
      return rpc.daemon.link.probe({ url });
    },
    PROBE_DELAY_MS,
  );
  // 主机没有带上请求里的 Cookie 等内容，答回来的网页多半是登录页，按没查到处理。发给设备时本来就不带这些。
  const probe = computed<Lookup<LinkProbeResult>>(() => {
    const found = answer();
    return isWebPage(found) && destination().kind === "host" && hasRequestContext(options()) ? UNKNOWN : found;
  });

  // 运行统计每秒都变，单独取出目录，免得整份默认值跟着重算。
  const engineDir = computed(() => target.data()?.daemonField("runtimeStats")?.saveDir ?? "");
  const defaults = computed<HostDefaults | null>(() => {
    const data = destination().kind === "host" ? target.data() : null;
    return data === null ? null : hostDefaults(data, engineDir());
  });
  /** 原来选的主机已经移除：实际发往当前主机，那台的目录、分类与队列都不能沿用。 */
  const hostRemoved = computed(() => {
    const [value, ...rest] = chosen();
    return value !== undefined && rest.length === 0 && value.startsWith("host:") && hosts.get(value.slice("host:".length)) === undefined;
  });
  const targetValues = () => (hostRemoved() ? destinationValues(destination()) : chosen());
  const choice = () => choices()[placeKey(targetValues())] ?? NO_CHOICE;
  const place = computed<Place>(() => {
    const { saveDir, category, queueId } = choice();
    const known = defaults();
    if (known === null) {
      const dir = saveDir ?? "";
      return { saveDir: dir, chosen: dir !== "", category: AUTO, categoryId: null, queueId: "", requestDir: dir, route: null };
    }
    // 草稿或停留期间，选过的分类与队列可能已被删掉。
    const gone = category?.kind === "category" && !known.categories.some((item) => item.id === category.id);
    const mode = category === null || gone ? known.category : category;
    const only = links().length === 1 ? links()[0] : undefined;
    const name = recordFlv() ? recordingFileName(only?.fileName || null).output : only?.fileName || (probedFile(probe())?.fileName ?? "");
    const predicted = only === undefined ? null : routeSaveDir(known.route, name, only.url);
    const shown = saveDir ?? modeDir(mode, known.categories, known.saveDir, predicted);
    const route = eligibleRoute(known.route, mode, saveDir !== null, known.saveDir, known.saveDir);
    return {
      saveDir: shown,
      chosen: saveDir !== null,
      category: mode,
      categoryId: mode.kind === "category" ? mode.id : mode.kind === "auto" ? (matchedCategory(known.categories, predicted)?.id ?? null) : null,
      queueId: known.queues.find((queue) => queue.queueId === queueId)?.queueId ?? known.queueId,
      requestDir: route === null ? shown : known.saveDir,
      route,
    };
  });

  return {
    ...linkForm,
    capture,
    recordFlv,
    probe,

    files,
    addFiles(source, items) {
      const known = new Set(untracked(files).map((file) => file.item.key));
      const added = items.filter((item) => !known.has(item.key)).map((item) => ({ source, item }));
      batch(() => {
        files.update((current) => [...current, ...added]);
        failure.set(null);
      });
    },
    removeFiles(keys) {
      const gone = new Set(keys);
      files.update((current) => current.filter((file) => !gone.has(file.item.key)));
    },

    destination,
    setDestination(values) {
      batch(() => {
        chosen.set(values);
        failure.set(null);
      });
    },
    find,
    devices: computed(() => machines().filter((item) => item.hostId === null)),
    senders,
    target,
    defaults,
    place,
    setPlace(change) {
      batch(() => {
        choices.update((known) => {
          const key = placeKey(untracked(targetValues));
          return { ...known, [key]: { ...(known[key] ?? NO_CHOICE), ...change } };
        });
        failure.set(null);
      });
    },

    options,
    optionsOf: scoped.optionsOf,
    setOptions(change) {
      batch(() => {
        scoped.setOptions(change);
        failure.set(null);
      });
    },
    checkingFolder,
    ignoredOptions: () => (links().length > 1 && destination().kind === "host" ? afterCreation(options()) : []),
    optionLimits: scoped.limits,
    notices() {
      const present = new Set(files().map((file) => file.item.name));
      const missing = missingFiles().filter((name) => !present.has(name));
      return [
        ...(hostRemoved() ? [t("appNewHostRemoved", { host: hosts.name(session.hostId()) })] : []),
        ...(missing.length === 0 ? [] : [t("appNewFilesMissing", { names: missing.join(t("appListSeparator")) })]),
        ...(textTrimmed() ? [t("appNewTextTrimmed")] : []),
        ...scoped.notices(),
      ];
    },

    busy,
    failure,
    sending,
    stopped,
    uncertain,
    delivered,
    isEmpty: () => linkForm.text().trim() === "" && files().length === 0,
    clear() {
      batch(() => {
        clearLinks();
        recordFlv.set(false);
        files.set([]);
        chosen.set(currentHost());
        choices.set({});
        scoped.clear();
        missingFiles.set([]);
        textTrimmed.set(false);
        uncertain.set([]);
        delivered.set([]);
      });
    },
    snapshot: () =>
      untracked(() => ({
        ...snapshotLinks(),
        ...(recordFlv() ? { recordFlv: true } : {}),
        destination: targetValues(),
        ...choice(),
        ...scoped.snapshot(),
        files: files(),
        missingFiles: missingFiles(),
        textTrimmed: textTrimmed(),
        delivered: delivered(),
        uncertain: uncertain(),
      })),
  };
}

/** 任何一个链接用到的、改过的选项。 */
export function usedOptions(form: Pick<NewTaskForm, "links" | "options" | "optionsOf">): OptionId[] {
  const links = form.links();
  if (links.length <= 1) return changedOptions(form.options(), true);
  return [...new Set(links.flatMap(({ url }) => changedOptions(form.optionsOf(url), true)))];
}

const placeKey = (values: readonly string[]): string => values.join("\n");
