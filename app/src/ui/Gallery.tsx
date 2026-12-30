// 开发用陈列页：全部组件与状态，供截图验收；不进正式路由。
// 打开：`nsh run src/ui/Gallery.tsx --target ios`（或 `android`）。右上角换外观与强调色。
import type { JSX } from "nsh";
import { colorScheme, effect, mount, setColorScheme, signal, View } from "nsh";
import { createNavStack, NavStack } from "nsh/base";
import { ACCENT_PRESETS, type Accent, applyAccent, customAccent, presetAccent } from "../theme";
import { ControlsGallery } from "./gallery/controls";
import { DetailPage, HistoryPage } from "./gallery/history";
import { LayoutGallery } from "./gallery/layout";
import { OverlaysGallery } from "./gallery/overlays";
import { showToast, startTicking, toast } from "./gallery/sample";
import { TransferGallery } from "./gallery/transfer";
import { type BarAction, Dock, dockInset, EmptyState, hasRail, HostPill, isWide, type NavItem, Page, SideRail, SplitPane, Toast } from "./index";

type Tab = "transfer" | "history" | "controls" | "layout";
type Route = { name: "root" } | { name: "detail"; file: string };

const TABS: readonly (NavItem & { key: Tab })[] = [
  { key: "transfer", label: "传输", icon: "download" },
  { key: "history", label: "历史", icon: "folders", badge: 3 },
  { key: "controls", label: "控件", icon: "sliders-horizontal" },
  { key: "layout", label: "容器与浮层", icon: "settings", badge: true },
];

const ACCENT_NAMES: Record<string, string> = { blue: "蓝", green: "绿", violet: "紫", rose: "玫红", orange: "橙", indigo: "靛蓝" };

const tab = signal<Tab>("transfer");
const accent = signal<Accent>(presetAccent("blue"));
const selecting = signal(false);
const history = createNavStack<Route>([{ name: "root" }]);
/** 双栏右侧打开的文件。 */
const opened = signal<string | null>(null);

function chooseAccent(next: Accent): void {
  accent.set(next);
  applyAccent(next);
}

function Gallery(): JSX.Element {
  startTicking();
  effect(() => {
    if (!toast()) return;
    const timer = setTimeout(() => toast.set(null), 3000);
    return () => clearTimeout(timer);
  });
  const nav = () => ({
    items: TABS,
    selected: tab(),
    onSelect: (key: string) => tab.set(key as Tab),
    newLabel: "新建下载",
    onNew: () => showToast({ text: "新建下载" }),
    newMenu: [
      { id: "paste", label: "粘贴并下载", icon: "clipboard-paste" as const, onSelect: () => showToast({ text: "粘贴并下载" }) },
      { id: "torrent", label: "种子文件", icon: "file-plus" as const, onSelect: () => showToast({ text: "种子文件" }) },
      { id: "scan", label: "扫码", icon: "scan-line" as const, onSelect: () => showToast({ text: "扫码" }) },
    ],
    progress:
      tab() === "transfer"
        ? null
        : { key: "transfer", value: 0.62, text: "3 个任务 · 12.4 MB/s", label: "3 个任务，12.4 MB/s", onPress: () => tab.set("transfer") },
    accessibilityLabel: "主导航",
  });
  const dockVisible = () => !selecting() && (tab() !== "history" || history.routes().length === 1);
  return (
    <View class="flex-1 flex-row bg-background">
      <If when={hasRail()}>
        <SideRail {...nav()} />
      </If>
      <View class="min-w-0 flex-1">
        <If when={tab() === "history"} else={<Showcase />}>
          <History />
        </If>
        <If when={!hasRail()}>
          <Dock {...nav()} visible={dockVisible()} />
        </If>
        <Toast toast={toast()} onDismiss={() => toast.set(null)} bottomInset={dockInset()} />
      </View>
    </View>
  );
}

function History(): JSX.Element {
  return (
    <If
      when={isWide()}
      else={
        <NavStack state={history} class="flex-1">
          {(route) =>
            route.name === "root" ? (
              <HistoryPage current={null} onOpen={(file) => history.push({ name: "detail", file })} onSelecting={(on) => selecting.set(on)} />
            ) : (
              <DetailPage name={route.file} onBack={() => history.pop()} />
            )
          }
        </NavStack>
      }
    >
      <SplitPane
        list={<HistoryPage embedded current={opened()} onOpen={(file) => opened.set(file)} onSelecting={(on) => selecting.set(on)} />}
        detail={opened() === null ? undefined : <DetailPage embedded name={opened() ?? ""} />}
        placeholder={<EmptyState icon="folders" title="选择一个任务" message="详情显示在这里。" />}
      />
    </If>
  );
}

function Showcase(): JSX.Element {
  return (
    <Page
      embedded
      dock
      title={TABS.find((item) => item.key === tab())?.label ?? ""}
      tag={<HostPill name="此手机" status="success" onPress={() => showToast({ text: "切换主机" })} />}
      actions={appearance()}
    >
      <If when={tab() === "transfer"}>
        <TransferGallery />
      </If>
      <If when={tab() === "controls"}>
        <ControlsGallery />
      </If>
      <If when={tab() === "layout"}>
        <LayoutGallery />
        <OverlaysGallery />
      </If>
    </Page>
  );
}

function appearance(): BarAction[] {
  const dark = colorScheme() === "dark";
  const choices = [
    ...ACCENT_PRESETS.map((preset) => ({ name: ACCENT_NAMES[preset.scheme] ?? preset.scheme, accent: presetAccent(preset.scheme) })),
    { name: "自定义（浅黄）", accent: customAccent(0xffe066) },
  ];
  return [
    {
      id: "gallery-accent",
      icon: "palette",
      label: "强调色",
      menu: choices.map((choice) => ({
        id: choice.name,
        label: choice.name,
        checked: accent().rgb === choice.accent.rgb,
        onSelect: () => chooseAccent(choice.accent),
      })),
    },
    {
      id: "gallery-scheme",
      icon: dark ? "sun" : "moon",
      label: dark ? "浅色外观" : "深色外观",
      onPress: () => setColorScheme(dark ? "light" : "dark"),
    },
  ];
}

mount(Gallery);
