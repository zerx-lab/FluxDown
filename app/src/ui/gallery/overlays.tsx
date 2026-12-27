// 陈列：面板、选择面板、确认面板、菜单与短提示。每一行打开一种浮层。
import type { JSX } from "nsh";
import { signal, View } from "nsh";
import {
  ActionMenu,
  Button,
  ConfirmPanel,
  ContextMenu,
  Field,
  IconButton,
  NumberField,
  Row,
  Section,
  type SelectOption,
  SelectSheet,
  Sheet,
  Text,
  TextArea,
} from "../index";
import { MB, showToast } from "./sample";

type Overlay = "auto" | "form" | "locked" | "single" | "multiple" | "confirm";

const QUEUES: readonly SelectOption[] = [
  { key: "default", label: "默认队列", detail: "同时 5 个" },
  { key: "night", label: "夜间下载", detail: "23:00 到 7:00" },
  { key: "charging", label: "仅在充电时", disabled: true, detail: "这台主机不支持" },
];

const HOURS: readonly SelectOption[] = Array.from({ length: 48 }, (_, index) => ({
  key: String(index),
  label: `${String(Math.floor(index / 2)).padStart(2, "0")}:${index % 2 === 0 ? "00" : "30"}`,
  detail: index < 12 ? "凌晨" : undefined,
}));

export function OverlaysGallery(): JSX.Element {
  const shown = signal<Overlay | null>(null);
  const close = () => shown.set(null);
  const queue = signal("default");
  const hours = signal<readonly string[]>(["46", "47"]);
  const links = signal("");
  const name = signal("");
  const limit = signal<number | null>(null);
  const deleting = signal(false);

  return (
    <>
      <Section title="面板" testID="gallery-sheets">
        <Row title="高度随内容" accessory="menu" onPress={() => shown.set("auto")} />
        <Row title="两段高度，底部操作固定" accessory="menu" onPress={() => shown.set("form")} />
        <Row title="只能用底部按钮关闭" accessory="menu" onPress={() => shown.set("locked")} />
        <Row
          title="单选"
          value={QUEUES.find((option) => option.key === queue())?.label}
          accessory="menu"
          onPress={() => shown.set("single")}
        />
        <Row title="多选，可搜索" value={`${hours().length} 个`} accessory="menu" onPress={() => shown.set("multiple")} />
        <Row title="确认删除" tone="destructive" accessory="none" onPress={() => shown.set("confirm")} />
      </Section>

      <Section title="菜单" testID="gallery-menus">
        <ContextMenu
          title="ubuntu-26.04-desktop.iso"
          surface="card"
          items={[
            { id: "select", label: "选择", icon: "square-check", onSelect: () => showToast({ text: "进入多选" }) },
            "divider",
            { id: "open", label: "打开", icon: "external-link", onSelect: () => {} },
            { id: "share", label: "分享", icon: "share-2", disabled: true, detail: "文件不在这台手机上", onSelect: () => {} },
            "divider",
            { id: "delete", label: "删除", icon: "trash-2", destructive: true, onSelect: () => shown.set("confirm") },
          ]}
        >
          <Row title="长按打开上下文菜单" onPress={() => showToast({ text: "点按" })} accessory="none" />
        </ContextMenu>
        <Row
          title="点按弹出操作菜单"
          control={
            <ActionMenu
              trigger={<IconButton icon="ellipsis" label="更多操作" />}
              items={[
                { id: "name", label: "名称", checked: true, onSelect: () => {} },
                { id: "size", label: "大小", checked: false, onSelect: () => {} },
                { id: "time", label: "完成时间", checked: false, onSelect: () => {} },
              ]}
            />
          }
        />
      </Section>

      <Section title="短提示" plain testID="gallery-toasts">
        <View class="flex-row flex-wrap gap-2">
          <Button size="sm" variant="secondary" label="普通" onPress={() => showToast({ text: "已复制链接" })} />
          <Button
            size="sm"
            variant="secondary"
            label="带动作"
            onPress={() => showToast({ text: "已移动到「夜间下载」", tone: "success", action: { label: "撤销", onPress: () => {} } })}
          />
          <Button
            size="sm"
            variant="secondary"
            label="失败"
            onPress={() => showToast({ text: "没有保存：主机没有响应。稍后会自动重试，也可以现在就重试。", tone: "error" })}
          />
        </View>
      </Section>

      <Sheet open={shown() === "auto"} onClose={close} title="下载到" description="选择保存文件的机器。">
        <Text tone="muted">内容多高,面板就多高。下滑、点背景或按返回都能关闭。</Text>
      </Sheet>

      <Sheet
        open={shown() === "form"}
        onClose={close}
        title="新建下载"
        size="half"
        footer={
          <View class="flex-row gap-3">
            <Button variant="secondary" label="稍后" onPress={close} />
            <View class="flex-1">
              <Button block label="开始下载" icon="download" onPress={close} />
            </View>
          </View>
        }
      >
        <TextArea
          label="链接"
          hideLabel
          value={links()}
          onChange={(value) => links.set(value)}
          kind="code"
          placeholder="粘贴链接，每行一个"
          trailing={<IconButton icon="clipboard-paste" label="粘贴" tone="primary" onPress={() => links.set("https://example.com/a.zip")} />}
        />
        <Field label="文件名" value={name()} onChange={(value) => name.set(value)} clearable placeholder="由网站决定" />
        <NumberField
          label="限速"
          value={limit()}
          onChange={(value) => limit.set(value)}
          placeholder="不限"
          units={[
            { key: "mb", label: "MB/s", factor: MB },
            { key: "kb", label: "KB/s", factor: 1024 },
          ]}
        />
      </Sheet>

      <Sheet
        open={shown() === "locked"}
        onClose={close}
        dismissible={false}
        title="正在配对"
        footer={<Button block variant="secondary" label="取消配对" onPress={close} />}
      >
        <Text tone="muted">在电脑上确认配对请求。这段时间里手势和返回不会关闭面板。</Text>
      </Sheet>

      <SelectSheet
        open={shown() === "single"}
        onClose={close}
        title="移动到队列"
        options={QUEUES}
        selected={queue()}
        onSelect={(key) => queue.set(key)}
      />
      <SelectSheet
        multiple
        searchable
        open={shown() === "multiple"}
        onClose={close}
        title="下载时段"
        options={HOURS}
        selected={hours()}
        onChange={(keys) => hours.set(keys)}
        doneLabel={`使用 ${hours().length} 个时段`}
      />
      <ConfirmPanel
        open={shown() === "confirm"}
        onClose={close}
        title="删除 3 个任务?"
        message="任务在「书房的 NAS」上。"
        actions={[
          { id: "keep", label: "删除任务，保留文件", icon: "file-check", onPress: close },
          {
            id: "purge",
            label: "删除任务和文件",
            detail: "释放 12.4 GB,文件无法恢复。",
            icon: "trash-2",
            destructive: true,
            busy: deleting(),
            onPress: () => {
              deleting.set(true);
              setTimeout(() => {
                deleting.set(false);
                close();
              }, 1200);
            },
          },
        ]}
      />
    </>
  );
}
