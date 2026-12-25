// 陈列：文字、图标、按钮、选择与输入控件的各种状态。
import type { JSX } from "nsh";
import { signal, View } from "nsh";
import {
  Badge,
  Button,
  Checkbox,
  Chip,
  Divider,
  Field,
  FileIcon,
  Icon,
  IconButton,
  type IconName,
  NumberField,
  type NumberUnit,
  OtpField,
  RoundButton,
  SearchField,
  Section,
  Segmented,
  Skeleton,
  Slider,
  Spinner,
  StatusDot,
  type StatusTone,
  Stepper,
  Switch,
  Text,
  TextArea,
  type TextVariant,
} from "../index";
import { MB } from "./sample";

const ROLES: readonly { variant: TextVariant; sample: string }[] = [
  { variant: "metric", sample: "12.4" },
  { variant: "title", sample: "下载 Downloads" },
  { variant: "heading", sample: "新建下载 New download" },
  { variant: "body-strong", sample: "ubuntu-26.04-desktop.iso" },
  { variant: "body", sample: "行标题与正文 Body text" },
  { variant: "meta", sample: "4.6 GB · releases.ubuntu.com" },
  { variant: "caption", sample: "图表刻度 Caption" },
];

const FILES = ["发布说明.pdf", "封面.png", "预告片.mkv", "配乐.flac", "源码.zip", "安装包.apk", "main.rs", "没有扩展名"];

const ICONS: readonly IconName[] = ["download", "rss", "monitor-smartphone", "settings", "search", "pause", "play", "trash-2", "folder", "gauge"];

const STATUSES: readonly { status: StatusTone; label: string }[] = [
  { status: "success", label: "已连接" },
  { status: "active", label: "传输中" },
  { status: "busy", label: "正在重连" },
  { status: "idle", label: "未连接" },
  { status: "warning", label: "版本不同" },
  { status: "error", label: "密钥已失效" },
];

const SPEED_UNITS: readonly NumberUnit[] = [
  { key: "kb", label: "KB/s", factor: 1024 },
  { key: "mb", label: "MB/s", factor: MB },
];

export function ControlsGallery(): JSX.Element {
  return (
    <>
      <Section title="文字" testID="gallery-text">
        <View class="gap-3 p-4">
          <Each of={ROLES}>
            {(role) => (
              <Text variant={role().variant} numeric={role().variant === "metric"}>
                {role().sample}
              </Text>
            )}
          </Each>
          <Divider />
          <View class="flex-row flex-wrap gap-x-4 gap-y-1">
            <Text tone="muted">次要</Text>
            <Text tone="primary">强调</Text>
            <Text tone="success">成功</Text>
            <Text tone="warning">警告</Text>
            <Text tone="destructive">失败</Text>
          </View>
          <Text lines={1} ellipsis="middle">
            一个非常非常长的文件名会在中间省略并保留扩展名-final-v2-2026-12-24.tar.zst
          </Text>
        </View>
      </Section>

      <Section title="图标" testID="gallery-icons">
        <View class="gap-4 p-4">
          <View class="flex-row flex-wrap gap-4">
            <Each of={ICONS}>{(name) => <Icon name={name()} />}</Each>
          </View>
          <View class="flex-row flex-wrap gap-4">
            <Each of={FILES}>
              {(name) => (
                <View class="w-16 items-center gap-1">
                  <FileIcon name={name()} />
                  <Text variant="caption" tone="muted" lines={1} ellipsis="middle" align="center" class="self-stretch">
                    {name()}
                  </Text>
                </View>
              )}
            </Each>
            <FileIcon name="照片合集" kind="directory" />
          </View>
        </View>
      </Section>

      <Buttons />
      <Choices />
      <Inputs />

      <Section title="状态与占位" testID="gallery-status">
        <View class="gap-4 p-4">
          <View class="flex-row flex-wrap gap-x-4 gap-y-2">
            <Each of={STATUSES}>
              {(item) => (
                <View class="flex-row items-center gap-2">
                  <StatusDot status={item().status} />
                  <Text variant="meta">{item().label}</Text>
                </View>
              )}
            </Each>
          </View>
          <View class="flex-row flex-wrap gap-2">
            <Badge label="v0.9.2" />
            <Badge label="有更新" tone="primary" icon="arrow-up" />
            <Badge label="已校验" tone="success" icon="check" />
            <Badge label="空间不足" tone="warning" icon="triangle-alert" />
            <Badge label="校验失败" tone="error" icon="x" />
          </View>
          <View class="flex-row items-center gap-3">
            <Skeleton width={32} height={32} circle />
            <View class="flex-1 gap-2">
              <Skeleton width="70%" />
              <Skeleton width="40%" height={12} />
            </View>
            <Spinner size={24} tone="primary" />
          </View>
        </View>
      </Section>
    </>
  );
}

function Buttons(): JSX.Element {
  return (
    <Section title="按钮" testID="gallery-buttons">
      <View class="gap-4 p-4">
        <Button label="开始下载" icon="download" block />
        <View class="flex-row flex-wrap gap-3">
          <Button label="稍后" variant="secondary" />
          <Button label="切换主机" variant="ghost" />
          <Button label="移除主机" variant="destructive" />
        </View>
        <View class="flex-row flex-wrap gap-3">
          <Button label="正在提交" busy />
          <Button label="不可用" disabled />
          <Button label="小按钮" size="sm" variant="secondary" icon="plus" />
        </View>
        <View class="flex-row flex-wrap items-center gap-2">
          <IconButton icon="search" label="搜索" />
          <IconButton icon="funnel" label="筛选，已生效" selected />
          <IconButton icon="bell" label="通知，有新内容" dot />
          <IconButton icon="refresh-cw" label="正在刷新" busy />
          <IconButton icon="trash-2" label="删除" tone="destructive" />
          <IconButton icon="copy" label="复制" disabled />
        </View>
        <View class="flex-row flex-wrap items-center gap-3">
          <RoundButton icon="pause" label="暂停" />
          <RoundButton icon="play" label="继续" tone="muted" size={48} />
          <RoundButton icon="plus" label="新建下载" tone="primary" size={56} />
          <RoundButton icon="pause" label="正在暂停" busy />
        </View>
      </View>
    </Section>
  );
}

function Choices(): JSX.Element {
  const filter = signal("active");
  const mode = signal<"system" | "light" | "dark">("system");
  const wifi = signal(true);
  const files = signal(false);
  const threads = signal(16);
  const retries = signal(3);
  const video = signal(true);
  return (
    <Section title="选择" testID="gallery-choices">
      <View class="gap-4 p-4">
        <View class="flex-row flex-wrap gap-2">
          <Chip label="全部" count={128} selected={filter() === "all"} onPress={() => filter.set("all")} />
          <Chip label="未完成" count={3} selected={filter() === "active"} onPress={() => filter.set("active")} />
          <Chip label="筛选" icon="sliders-horizontal" />
          <If when={video()}>
            <Chip label="视频" selected onRemove={() => video.set(false)} removeLabel="移除条件：视频" />
          </If>
          <Chip label="不可用" disabled />
        </View>
        <Segmented
          accessibilityLabel="外观"
          selected={mode()}
          onSelect={(key) => mode.set(key)}
          options={[
            { key: "system", label: "跟随系统" },
            { key: "light", label: "浅色", icon: "sun" },
            { key: "dark", label: "深色", icon: "moon" },
          ]}
        />
        <View class="flex-row items-center gap-4">
          <Switch checked={wifi()} onChange={(on) => wifi.set(on)} accessibilityLabel="仅 Wi-Fi 下载" />
          <Switch checked={!wifi()} onChange={(on) => wifi.set(!on)} accessibilityLabel="移动网络下载" />
          <Switch checked onChange={() => {}} accessibilityLabel="不可用的开关" disabled />
        </View>
        <View>
          <Checkbox checked={files()} onChange={(on) => files.set(on)} label="同时删除文件" />
          <Checkbox checked="mixed" onChange={() => {}} label="全选（部分已选）" />
        </View>
        <View class="gap-1">
          <View class="flex-row justify-between">
            <Text>线程数</Text>
            <Text numeric tone="muted">
              {threads()}
            </Text>
          </View>
          <Slider value={threads()} onChange={(value) => threads.set(value)} min={1} max={64} accessibilityLabel="线程数" />
        </View>
        <View class="flex-row items-center justify-between gap-3">
          <Text class="shrink">失败后重试</Text>
          <Stepper
            value={retries()}
            onChange={(value) => retries.set(value)}
            max={10}
            format={(value) => (value === 0 ? "不重试" : `${value} 次`)}
            accessibilityLabel="失败后重试"
          />
        </View>
      </View>
    </Section>
  );
}

function Inputs(): JSX.Element {
  const query = signal("");
  const name = signal("书房的 NAS");
  const secret = signal("s3cr3t-key");
  const links = signal("https://releases.ubuntu.com/26.04/ubuntu-26.04-desktop.iso\nmagnet:?xt=urn:btih:…");
  const limit = signal<number | null>(8 * MB);
  const port = signal<number | null>(17800);
  const code = signal("482");
  return (
    <Section title="输入" testID="gallery-inputs">
      <View class="gap-5 p-4">
        <SearchField value={query()} onChange={(value) => query.set(value)} placeholder="搜索任务、设置和动作" />
        <Field label="主机名称" value={name()} onChange={(value) => name.set(value)} clearable hint="只在这台手机上显示。" />
        <Field
          label="访问密钥"
          value={secret()}
          onChange={(value) => secret.set(value)}
          secret
          icon="key-round"
          error="密钥已失效。在主机的「API 服务」里生成新的密钥。"
        />
        <Field label="下载链接" value="https://example.com/file.zip" onChange={() => {}} kind="url" readOnly />
        <TextArea
          label="链接"
          value={links()}
          onChange={(value) => links.set(value)}
          kind="code"
          trailing={<IconButton icon="clipboard-paste" label="粘贴" tone="primary" />}
        />
        <NumberField label="限速" value={limit()} onChange={(value) => limit.set(value)} units={SPEED_UNITS} placeholder="不限" />
        <NumberField label="端口" value={port()} onChange={(value) => port.set(value)} min={1} max={65535} hint="1 到 65535。" />
        <OtpField label="配对码" value={code()} onChange={(value) => code.set(value)} hint="在电脑的「设备」页查看。" />
      </View>
    </Section>
  );
}
