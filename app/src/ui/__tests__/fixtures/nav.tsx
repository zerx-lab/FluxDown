// 测试用界面：底部栏与侧栏。iOS 的新建按钮与传输胶囊由根页放置，这里放在同一层。
import { mount, platform, signal, Text, View } from "nsh";
import { dockInset, hasRail } from "../../env";
import { Field } from "../../Field";
import { DockFloat } from "../../ios/TabDock";
import { Dock, SideRail } from "../../nav";
import type { SideRailProps } from "../../navItem";

const selected = signal("downloads");
const log = signal("-");
const pushed = signal(false);
const selecting = signal(false);
const transferring = signal(false);
const failures = signal(2);
const note = signal("");

const items = () => [
  { key: "downloads", label: "下载", icon: "download" as const },
  { key: "feeds", label: "订阅", icon: "rss" as const, badge: true },
  { key: "devices", label: "设备", icon: "monitor-smartphone" as const, badge: failures() },
  { key: "settings", label: "设置", icon: "settings" as const },
];

function App() {
  const nav = (): SideRailProps => ({
    items: items(),
    selected: selected(),
    onSelect: (key) => {
      log.set(`${key === selected() ? "再点" : "切到"} ${key}`);
      selected.set(key);
    },
    newLabel: "新建下载",
    onNew: () => log.set("新建"),
    newMenu: [{ id: "paste", label: "粘贴并下载", icon: "clipboard-paste", onSelect: () => log.set("粘贴并下载") }],
    progress: transferring()
      ? { key: "downloads", value: 0.4, text: "3 个任务 · 12.4 MB/s", label: "3 个任务，12.4 MB/s", onPress: () => log.set("回到下载页") }
      : null,
    accessibilityLabel: "主导航",
  });
  return (
    <View class="flex-1 flex-row">
      <If when={hasRail()}>
        <SideRail {...nav()} />
      </If>
      <View class="flex-1">
        <Text>{log()}</Text>
        <Text testID="inset">{dockInset()}</Text>
        <Text onPress={() => pushed.update((value) => !value)}>进出二级页</Text>
        <Text onPress={() => selecting.update((value) => !value)}>进出多选</Text>
        <Text onPress={() => transferring.update((value) => !value)}>开始或停止传输</Text>
        <Text onPress={() => failures.set(120)}>更多失败</Text>
        <Field label="备注" value={note()} onChange={(next) => note.set(next)} />
        <If when={platform.os === "ios"}>
          <DockFloat />
        </If>
        <If when={!hasRail()}>
          <Dock {...nav()} visible={!selecting()} pushed={pushed()} />
        </If>
      </View>
    </View>
  );
}

mount(App);
