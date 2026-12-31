// 登记表：各域在自己的 `register()` 里登记页面与扩展点。壳层和公共页面只读这里，不引用域内文件。
// 登记都在界面出现之前完成，之后不再变化。
// BT / eD2K 只从 `features/p2p` 登记；没有登记的内容，公共页面不出现对应入口。
import type { JSX } from "nsh";
import type { CaptureRequest } from "../bridge";
import type { CreateGroupRequest, CreateTaskRequest, SelectionKind, SelectionRequestDto, TaskDto } from "../shared/protocol";
import type { SessionRpc, TargetSession, TransferTotals } from "../store";
import type { ActionEntry, IconName, SheetCloseReason } from "../ui";
import type { RouteName, Routes, SheetName, Sheets, TabKey } from "./routes";

// —— 页面与面板 ——

export interface TabEntry {
  /** 根页：`<Page title=…>`。二级页加 `variant="pushed"`。`dock`、`embedded`、`onBack` 由壳层决定，都不用传。 */
  page: () => JSX.Element;
  /** 导航项上的圆点或数量。 */
  badge?: () => boolean | number;
  /** 新建按钮在这一页新建什么；缺省是新建下载。页面的标题栏不再放同一个动作。 */
  create?: Pick<CommandEntry, "title" | "available" | "run">;
}

export type RouteComponent<Name extends RouteName = RouteName> = (props: { params: Routes[Name] }) => JSX.Element;

export interface RouteOptions {
  /**
   * 盖满整个窗口：宽屏不进右栏，画在侧栏与双栏之上，从它里面打开的页也在那一层。手机上与其他二级页一样推入。
   * 同名的页全应用只有一份：再次打开时切到它所在的标签、退回到它，新的参数不生效，要换内容请改本域自己的状态。
   */
  cover?: boolean;
}

export interface SheetOptions {
  /**
   * 属于打开那一刻的主机：里面能用 `usePageHost()`，换主机时自动关闭，不重建。
   * 缺省不受换主机影响。
   */
  hostScoped?: boolean;
}

/** 原样展开到 `Sheet`、`SelectSheet` 或 `ConfirmPanel`：`<Sheet {...props.sheet} title="…">`。 */
export interface SheetControl {
  readonly open: boolean;
  /**
   * 关闭。`Sheet` 带着原因调用时是用户要关，有没保存的内容（`useUnsaved`）先问；
   * 保存完成后自己关闭不带参数，不再问。
   */
  readonly onClose: (event?: { reason: SheetCloseReason }) => void;
  readonly onExited: () => void;
}

export type SheetComponent<Name extends SheetName = SheetName> = (props: {
  params: Sheets[Name];
  sheet: SheetControl;
}) => JSX.Element;

const tabs = new Map<TabKey, TabEntry>();
const routes = new Map<RouteName, { component: RouteComponent<never>; cover: boolean }>();
const sheets = new Map<SheetName, { component: SheetComponent<never>; hostScoped: boolean }>();

export function registerTab(tab: TabKey, entry: TabEntry): void {
  tabs.set(tab, entry);
}

export function registerRoute<Name extends RouteName>(name: Name, component: RouteComponent<Name>, options?: RouteOptions): void {
  routes.set(name, { component, cover: options?.cover ?? false });
}

export function registerSheet<Name extends SheetName>(name: Name, component: SheetComponent<Name>, options?: SheetOptions): void {
  sheets.set(name, { component, hostScoped: options?.hostScoped ?? false });
}

export const tabEntry = (tab: TabKey): TabEntry | undefined => tabs.get(tab);

export const routeComponent = (name: RouteName): RouteComponent | undefined =>
  routes.get(name)?.component as RouteComponent | undefined;

export const isCoverRoute = (name: RouteName): boolean => routes.get(name)?.cover === true;

export const sheetComponent = (name: SheetName): SheetComponent | undefined =>
  sheets.get(name)?.component as SheetComponent | undefined;

export const isHostSheet = (name: SheetName): boolean => sheets.get(name)?.hostScoped === true;

// —— 设置页 ——

/** 首页的分组与次序，和电脑端设置的侧栏相同；没有页的组不出现。 */
export const SETTINGS_GROUPS = ["app", "download", "network", "system"] as const;

export type SettingsGroup = (typeof SETTINGS_GROUPS)[number];

/** `app` 存在这台设备上，`host` 存在当前主机上。 */
export type SettingsScope = "app" | "host";

export interface SettingsKeyword {
  /** 条目名或别名。 */
  text: string;
  /** 打开后定位到的条目，原样交给页面的 `focus`；没有就只打开这一页。 */
  focus?: string;
  /** 条目现在没有显示的原因，如「先打开「计算哈希」」；此时 `focus` 指向要先打开的那一项。 */
  note?: string;
}

interface SettingsPageBase {
  id: string;
  scope: SettingsScope;
  /** 组内或父页内的次序，小的在前。 */
  order?: number;
  title: () => string;
  icon: IconName;
  /** 供搜索：页内的每个条目与常见别名。 */
  keywords: () => readonly SettingsKeyword[];
  /** 要不要出现，缺省出现；响应式。用于启动后才知道系统有没有的能力。当前主机不能用时照常出现，写 `available`。 */
  shown?: () => boolean;
  /** 现在不能用的原因，写明在哪种主机上可用，或先打开哪一项；可用时为 null。 */
  available?: () => string | null;
  /**
   * 不能用时改去的页，多半能满足同样的需要；`hint` 拿到那一页的标题，写明什么时候改用它。
   * 只在 `available` 给出原因时生效；那一页也不能用时不提供跳转。
   */
  instead?: () => { page: string; focus?: string; hint?: (title: string) => string } | null;
  /** 首页或父页里那一行右侧的当前值。 */
  value?: () => string | undefined;
  component: (props: { focus?: string }) => JSX.Element;
}

/** 分类列在首页的一组里；子页放少用的设置，由父页里的 `SubpageRow` 打开。 */
export type SettingsPageEntry = SettingsPageBase &
  ({ group: SettingsGroup; parent?: undefined } | { group?: undefined; parent: string });

const settings = new Map<string, SettingsPageEntry>();

/** 用 `router.open({ name: "settings", page: id })` 打开。 */
export function registerSettingsPage(entry: SettingsPageEntry): void {
  settings.set(entry.id, {
    ...entry,
    keywords: () => [...entry.keywords(), ...parts.filter(({ page }) => page === entry.id).flatMap((part) => part.keywords())],
  });
}

/** 公共设置页里只属于某个域的条目，如「速度与连接」里的上传限速。 */
export interface SettingsPart {
  page: string;
  /** 放在那一页的哪个位置；名称由那一页约定。 */
  slot: string;
  keywords: () => readonly SettingsKeyword[];
  component: () => JSX.Element;
}

const parts: SettingsPart[] = [];

export function registerSettingsPart(part: SettingsPart): void {
  parts.push(part);
}

export const settingsParts = (page: string, slot: string): SettingsPart[] =>
  parts.filter((part) => part.page === page && part.slot === slot);

const isShown = (entry: SettingsPageEntry): boolean => entry.shown?.() ?? true;

/** 没有登记，或现在不该出现时为 undefined。 */
export function settingsPage(id: string): SettingsPageEntry | undefined {
  const entry = settings.get(id);
  return entry !== undefined && isShown(entry) ? entry : undefined;
}

/** 现在该出现的页，按分组与次序排好，子页紧跟父页。在绑定或 `computed` 里读，才会跟着 `shown` 变。 */
export function settingsPages(): SettingsPageEntry[] {
  const shown = [...settings.values()].filter(isShown).sort(byOrder);
  const childrenOf = (id: string) => shown.filter(({ parent }) => parent === id);
  const listed = SETTINGS_GROUPS.flatMap((group) =>
    shown.filter((entry) => entry.group === group).flatMap((entry) => [entry, ...childrenOf(entry.id)]),
  );
  return [...listed, ...shown.filter((entry) => !listed.includes(entry))];
}

// —— 任务动作 ——

/** 菜单分段，按使用频率排列（DESIGN §4.3）。 */
export const TASK_ACTION_SECTIONS = ["use", "transfer", "edit", "delete"] as const;

export type TaskActionPlace = "list" | "selection" | "detail";

/** `hidden` 不出现；给出原因时照常出现但不能点。 */
export type TaskActionState = "ready" | "hidden" | { reason: string };

export interface TaskActionEntry {
  id: string;
  section: (typeof TASK_ACTION_SECTIONS)[number];
  /** 段内次序，小的在前。 */
  order?: number;
  /** 出现在哪里：`bar` 是直接露出的按钮，`menu` 收在菜单里。 */
  places: Partial<Record<TaskActionPlace, "bar" | "menu">>;
  /** 图标与文字随任务状态变化，如暂停与继续。列表菜单与详情页只传一个任务。 */
  icon: (tasks: readonly TaskDto[]) => IconName;
  label: (tasks: readonly TaskDto[]) => string;
  destructive?: boolean;
  state: (tasks: readonly TaskDto[]) => TaskActionState;
  /** 列表行右滑执行它；一个任务有几项可用时取次序最前的。 */
  swipe?: boolean;
  /**
   * 自己处理确认、触感与失败，不拒绝。答复 `true` = 对全部目标生效，多选随之退出；
   * 用户取消、部分失败、有任务被跳过，或只是打开了页面、面板时为 `false`。
   */
  run: (tasks: readonly TaskDto[]) => Promise<boolean>;
}

const actions = new Map<string, TaskActionEntry>();

export function registerTaskAction(entry: TaskActionEntry): void {
  actions.set(entry.id, entry);
}

const actionSources: (() => readonly TaskActionEntry[])[] = [];

/** 随当前主机变化的动作，如插件贡献的命令；在绑定里读取，编号自己保证唯一。 */
export function registerTaskActionSource(source: () => readonly TaskActionEntry[]): void {
  actionSources.push(source);
}

export const taskAction = (id: string): TaskActionEntry | undefined => actions.get(id);

function pickActions(tasks: readonly TaskDto[], wanted: (entry: TaskActionEntry) => boolean): TaskActionEntry[] {
  const section = (entry: TaskActionEntry) => TASK_ACTION_SECTIONS.indexOf(entry.section);
  return [...actions.values(), ...actionSources.flatMap((source) => source())]
    .filter((entry) => wanted(entry) && entry.state(tasks) !== "hidden")
    .sort((a, b) => section(a) - section(b) || byOrder(a, b));
}

/** 某处要显示的动作，按分段与次序排好；已去掉 `hidden`。 */
export const taskActions = (
  place: TaskActionPlace,
  kind: "bar" | "menu",
  tasks: readonly TaskDto[],
): TaskActionEntry[] => pickActions(tasks, (entry) => entry.places[place] === kind);

/** 列表行右滑执行的动作；没有适用的为 undefined。 */
export const taskSwipe = (tasks: readonly TaskDto[]): TaskActionEntry | undefined =>
  pickActions(tasks, (entry) => entry.swipe === true)[0];

/** 直接交给 `ContextMenu` / `ActionMenu` 的条目：段间有分隔，不能用的写明原因。 */
export function taskMenu(place: TaskActionPlace, tasks: readonly TaskDto[]): ActionEntry[] {
  const entries: ActionEntry[] = [];
  let previous: TaskActionEntry | undefined;
  for (const entry of taskActions(place, "menu", tasks)) {
    if (previous !== undefined && previous.section !== entry.section) entries.push("divider");
    previous = entry;
    const state = entry.state(tasks);
    entries.push({
      id: entry.id,
      label: entry.label(tasks),
      icon: entry.icon(tasks),
      destructive: entry.destructive,
      ...(typeof state === "object" ? { disabled: true, detail: state.reason } : {}),
      onSelect: () => void entry.run(tasks),
    });
  }
  return entries;
}

// —— 任务的其他扩展点 ——

/** 详情页的一个分段。 */
export interface TaskSectionEntry {
  id: string;
  order: number;
  title: () => string;
  /** 只显示该任务有的分段。 */
  visible: (task: TaskDto) => boolean;
  component: (props: { taskId: string }) => JSX.Element;
}

/** 列表筛选条上的一项；没有匹配的任务时不出现。 */
export interface TaskFilterEntry {
  id: string;
  order: number;
  label: () => string;
  matches: (task: TaskDto) => boolean;
}

/** 列表行与详情页状态句后面补充的一句，如正在上传的速度；没有时为 null。 */
export type TaskNote = (task: TaskDto) => string | null;

/** 主机现在不会下载这个任务的原因，如已关闭 BT；没有时为 null。「继续」「重新下载」等据此停用或跳过它。 */
export type TaskBlock = (task: TaskDto) => string | null;

/** 传输面板合计后面补充的一句，如上传速度；没有时为 null。 */
export type TransferNote = (totals: TransferTotals) => string | null;

/**
 * 「全部恢复」时主机还会一并重新开始的其他工作，如做种。`tasks` 是主机的全部任务，`text` 是已经写好的前半句，没有时为 null。
 * 返回补上这部分的整句；没有要补的就原样返回 `text`。
 */
export type ResumeAllNote = (tasks: readonly TaskDto[], text: string | null) => string | null;

const sections = new Map<string, TaskSectionEntry>();
const filters = new Map<string, TaskFilterEntry>();
const notes: TaskNote[] = [];
const blocks: TaskBlock[] = [];
const totalNotes: TransferNote[] = [];
const resumeNotes: ResumeAllNote[] = [];

export function registerTaskSection(entry: TaskSectionEntry): void {
  sections.set(entry.id, entry);
}

const sectionSources: (() => readonly TaskSectionEntry[])[] = [];

/** 随当前主机变化的分段，如插件的任务详情视图；在绑定里读取。 */
export function registerTaskSectionSource(source: () => readonly TaskSectionEntry[]): void {
  sectionSources.push(source);
}

export function registerTaskFilter(entry: TaskFilterEntry): void {
  filters.set(entry.id, entry);
}

export function registerTaskNote(note: TaskNote): void {
  notes.push(note);
}

export function registerTaskBlock(block: TaskBlock): void {
  blocks.push(block);
}

export function registerTransferNote(note: TransferNote): void {
  totalNotes.push(note);
}

export function registerResumeAllNote(note: ResumeAllNote): void {
  resumeNotes.push(note);
}

export const taskSections = (): TaskSectionEntry[] =>
  [...sections.values(), ...sectionSources.flatMap((source) => source())].sort(byOrder);
export const taskFilters = (): TaskFilterEntry[] => [...filters.values()].sort(byOrder);
export const taskNotes = (task: TaskDto): string[] =>
  notes.map((note) => note(task)).filter((text): text is string => text !== null);

export function taskBlock(task: TaskDto): string | null {
  for (const block of blocks) {
    const reason = block(task);
    if (reason !== null) return reason;
  }
  return null;
}

export const transferNotes = (totals: TransferTotals): string[] =>
  totalNotes.map((note) => note(totals)).filter((text) => text !== null);

/** 「全部恢复」的结果说明；什么都没有恢复时为 null。 */
export const resumeAllText = (tasks: readonly TaskDto[], text: string | null): string | null =>
  resumeNotes.reduce((written, note) => note(tasks, written), text);

// —— 选择请求 ——

export interface SelectionEntry<Type extends SelectionKind["type"] = SelectionKind["type"]> {
  type: Type;
  /** true 时同类请求合并在一个面板里处理，`requests` 随快照增减。 */
  grouped?: boolean;
  /** 答复后请求从快照消失，面板自动关闭；划走等于稍后处理。 */
  component: (props: { requests: readonly SelectionRequest<Type>[]; sheet: SheetControl }) => JSX.Element;
}

export type SelectionRequest<Type extends SelectionKind["type"] = SelectionKind["type"]> = SelectionRequestDto & {
  kind: Extract<SelectionKind, { type: Type }>;
};

const selectionEntries = new Map<string, SelectionEntry<never>>();

/** 没有登记的种类不会自动弹出。 */
export function registerSelection<Type extends SelectionKind["type"]>(entry: SelectionEntry<Type>): void {
  selectionEntries.set(entry.type, entry as unknown as SelectionEntry<never>);
}

export const selectionEntry = (type: SelectionKind["type"]): SelectionEntry | undefined =>
  selectionEntries.get(type) as SelectionEntry | undefined;

// —— 新建下载 ——

export interface NewTaskItem {
  key: string;
  name: string;
  size: number | null;
}

/** 目标主机现在收不了某类内容，以及在哪个设置页可以打开。 */
export interface IntakeProblem {
  text: string;
  /** 设置页 id 与要定位到的条目，同 `Routes.settings`。 */
  page: string;
  focus?: string;
}

/** 提交之前按目标主机的配置判断；能收时为 null。 */
export type IntakeCheck = (host: { name: string; config: Readonly<Record<string, string>> }) => IntakeProblem | null;

/** 链接之外的来源，如本地文件。挑出的条目并入新建下载的清单，提交时由来源自己建任务。 */
export interface NewTaskSource {
  id: string;
  /** 底部栏长按菜单与新建面板里的按钮。 */
  label: () => string;
  icon: IconName;
  /** 让用户挑选；取消时为空数组。 */
  pick: () => Promise<readonly NewTaskItem[]>;
  /** 唤起请求里属于这个来源的条目。 */
  fromCapture?: (request: CaptureRequest) => readonly NewTaskItem[];
  problem?: IntakeCheck;
  /** `failed` 里 `spent` 的条目可能已经建好，不能原样重发，要请用户重新挑选。 */
  submit: (
    items: readonly NewTaskItem[],
    options: { sessionId: string; saveDir: string; queueId: string; startPaused: boolean },
  ) => Promise<{ created: readonly string[]; failed: readonly { name: string; message: string; spent?: boolean }[] }>;
}

/** http(s) / ftp 之外能下载的链接。没有登记的协议，新建面板按不支持处理。 */
export interface LinkScheme {
  /** 小写、带冒号，如 `magnet:`。 */
  scheme: string;
  /** 识别结果里的类型名。 */
  label: () => string;
  icon: IconName;
  problem?: IntakeCheck;
}

/** 新建下载里由某个域补充的、关于目标主机的说明，如缺外部组件。 */
export interface NewTaskNoticeProps {
  /** 任务要建在哪台主机上；发给只收链接的设备时为 null。 */
  hostId: string | null;
  /** 那台主机的数据；还没连上时为 null。 */
  data: TargetSession["data"] | null;
  /** 有声音在另一个文件里的链接。 */
  separateAudio: boolean;
  /** 收起面板、打开那台主机的一个设置页；外部确认窗里打不开，没有这一项。 */
  openSettings?: (page: string) => void;
}

export type NewTaskNotice = (props: NewTaskNoticeProps) => JSX.Element;

let newTaskNoticeComponent: NewTaskNotice | undefined;

export function registerNewTaskNotice(notice: NewTaskNotice): void {
  newTaskNoticeComponent = notice;
}

export const newTaskNotice = (): NewTaskNotice | undefined => newTaskNoticeComponent;

const sources = new Map<string, NewTaskSource>();
const schemes = new Map<string, LinkScheme>();

export function registerNewTaskSource(source: NewTaskSource): void {
  sources.set(source.id, source);
}

export function registerLinkScheme(scheme: LinkScheme): void {
  schemes.set(scheme.scheme, scheme);
}

export const newTaskSources = (): NewTaskSource[] => [...sources.values()];

export function linkScheme(url: string): LinkScheme | undefined {
  const end = url.indexOf(":");
  return end < 0 ? undefined : schemes.get(url.slice(0, end + 1).toLowerCase());
}

// —— 新建下载：链接其实是一批文件 ——

/** 组里由挑选决定的部分，至少是选中的条目；请求头、目录、队列等按新建下载里填的。 */
export type PickedFiles = Partial<CreateGroupRequest> & Pick<CreateGroupRequest, "items">;

/** 挑文件的面板，叠在新建下载上面。建组由新建下载做。 */
export interface FilePickerProps {
  open: boolean;
  /** 退场动画结束。 */
  onExited: () => void;
  /** 放弃挑选，回到表单。 */
  onClose: () => void;
  /** 建组请求发出去了还没有答复：不能关，不能再点。 */
  busy: boolean;
  /** 现在不能提交的原因，如主机断开。 */
  blocked: string | null;
  /** 上一次提交没有成功的原因。 */
  error: string | null;
  /** 填了计划时间：建好后到点开始，没有「稍后」。 */
  scheduled: boolean;
  /** 填过、按一批文件下载时不生效的项；没有时为空串。 */
  ignored: string;
  onConfirm: (picked: PickedFiles, later: boolean) => void;
}

export interface LinkFiles {
  picker: (props: FilePickerProps) => JSX.Element;
}

export interface LinkFilesEntry {
  /** 查询期间写在主按钮上方的话。 */
  checking: () => string;
  /** 用建任务的请求查一个 http(s) 链接。null：按单个文件直接建任务，超时与失败也答 null。不拒绝。 */
  find: (rpc: SessionRpc, request: CreateTaskRequest) => Promise<LinkFiles | null>;
}

let linkFilesEntry: LinkFilesEntry | undefined;

/** 没有登记时，新建下载直接建任务。 */
export function registerLinkFiles(entry: LinkFilesEntry): void {
  linkFilesEntry = entry;
}

export const linkFiles = (): LinkFilesEntry | undefined => linkFilesEntry;

// —— 订阅源：内置抓取之外的提供方 ——

export interface FeedProviderProps {
  providerId: string;
  /** 交给提供方的配置，原样保存。 */
  providerConfig: string;
  error: (key: "providerId" | "providerConfig") => string | null;
  readOnly: boolean;
  /** 已有的订阅源：放在分组里，改动立即保存，文字在离开输入框时才交出。新建时每次输入都交出。 */
  saved: boolean;
  /** 立即保存时返回是否保存成功。 */
  onChange: (patch: { providerId?: string; providerConfig?: string }) => void | Promise<boolean>;
}

let feedProviderPart: ((props: FeedProviderProps) => JSX.Element) | undefined;

export function registerFeedProvider(part: (props: FeedProviderProps) => JSX.Element): void {
  feedProviderPart = part;
}

/** 没有登记时，订阅源只有内置抓取。 */
export const feedProvider = (): ((props: FeedProviderProps) => JSX.Element) | undefined => feedProviderPart;

// —— 全局搜索里的动作 ——

export interface CommandEntry {
  id: string;
  title: () => string;
  icon: IconName;
  /** 别名；标题本身不用重复写。 */
  keywords?: () => readonly string[];
  /** 现在不能用的原因；可用时为 null。 */
  available?: () => string | null;
  run: () => void | Promise<void>;
}

const commands = new Map<string, CommandEntry>();

export function registerCommand(entry: CommandEntry): void {
  commands.set(entry.id, entry);
}

const commandSources: (() => readonly CommandEntry[])[] = [];

/** 随当前主机变化的动作，如插件的页面与命令；在绑定里读取。 */
export function registerCommandSource(source: () => readonly CommandEntry[]): void {
  commandSources.push(source);
}

export const commandEntries = (): CommandEntry[] => [...commands.values(), ...commandSources.flatMap((source) => source())];

function byOrder(a: { order?: number }, b: { order?: number }): number {
  return (a.order ?? 0) - (b.order ?? 0);
}
