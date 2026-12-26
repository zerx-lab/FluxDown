// 陈列：分组与行、横幅、空状态、折叠区、主机标签、拖动排序。
import type { JSX } from "nsh";
import { signal, View } from "nsh";
import {
  Banner,
  Button,
  Card,
  Disclosure,
  EmptyState,
  FileIcon,
  HostPill,
  ReorderList,
  Row,
  Section,
  StatusDot,
  Switch,
  Text,
} from "../index";
import { showToast } from "./sample";

export function LayoutGallery(): JSX.Element {
  return (
    <>
      <Rows />

      <Section title="拖动排序" description="按住右侧把手拖动；点按把手可上移、下移。" testID="gallery-reorder">
        <Queues />
      </Section>

      <Section title="横幅" plain testID="gallery-banners">
        <Banner
          tone="error"
          title="连不上「书房的 NAS」"
          message="对方没有响应。检查它是否开机，以及手机是否在同一个网络。"
          actions={[
            { label: "重试", onPress: () => showToast({ text: "正在重试" }) },
            { label: "切换主机", onPress: () => showToast({ text: "打开主机切换" }) },
          ]}
        />
        <ClosableBanner />
        <Banner tone="info" title="有 1 个下载等待选择文件" actions={[{ label: "选择文件", onPress: () => {} }]} />
        <Banner tone="success" title="主机已更新到 0.9.2" />
      </Section>

      <Section title="主机标签" plain testID="gallery-host">
        <View class="flex-row flex-wrap gap-2">
          <HostPill name="此手机" status="success" onPress={() => {}} />
          <HostPill name="书房的 NAS" status="busy" detail="正在重连" onPress={() => {}} />
          <HostPill name="办公室的电脑" status="error" detail="密钥已失效" onPress={() => {}} />
          <HostPill name="一台名字特别特别长的家庭影音服务器" status="warning" detail="版本不同" onPress={() => {}} />
        </View>
      </Section>

      <Section title="卡片与折叠区" plain testID="gallery-cards">
        <Card padding="md" onPress={() => showToast({ text: "打开账户" })} accessibilityLabel="账户，专业版">
          <Text variant="heading">专业版</Text>
          <Text variant="meta" tone="muted">
            整张卡片可以按下。
          </Text>
        </Card>
        <Options />
      </Section>

      <Section title="空状态" testID="gallery-empty">
        <EmptyState
          icon="inbox"
          title="还没有下载"
          message="粘贴一个链接，或者管理电脑、NAS 上的下载。"
          actions={[
            { label: "粘贴链接", icon: "clipboard-paste", onPress: () => {} },
            { label: "添加电脑或 NAS", onPress: () => {} },
          ]}
        />
      </Section>
    </>
  );
}

function Rows(): JSX.Element {
  const wifi = signal(true);
  const failing = signal(false);
  return (
    <Section
      title="「书房的 NAS」的下载设置"
      description="改动立即保存到这台主机。"
      action={<Button variant="ghost" size="sm" label="恢复默认" onPress={() => {}} />}
      footer="修改线程数只影响之后开始的下载。"
      testID="gallery-rows"
    >
      <Row
        title="保存位置"
        icon="folder"
        description="/volume1/downloads/影视与音乐/2026 年度整理/待归档"
        onPress={() => {}}
      />
      <Row title="同时下载" icon="download" value="5 个" accessory="menu" onPress={() => {}} />
      <Row title="仅在 Wi-Fi 下下载" icon="network" toggle={{ checked: wifi(), onChange: (on) => wifi.set(on) }} />
      <Row
        title="系统代理"
        description="沿用系统的网络代理。"
        error={failing() ? "没有保存：主机拒绝了这个地址。" : null}
        toggle={{ checked: failing(), onChange: (on) => failing.set(on) }}
      />
      <Row title="全局限速" value="不限" readOnly description="正在重连，暂时不能修改。" />
      <Row title="检查更新" icon="refresh-cw" busy onPress={() => {}} />
      <Row title="使用说明" icon="globe" accessory="external" onPress={() => {}} />
      <Row title="电脑" leading={<StatusDot status="success" />} value="0.9.2" control={<Switch checked onChange={() => {}} accessibilityLabel="启用电脑" />} />
      <Row title="当前打开的任务" leading={<FileIcon name="a.mkv" />} description="平板双栏里的选中项" selected onPress={() => {}} />
      <Row title="移除主机" icon="trash-2" tone="destructive" accessory="none" onPress={() => {}} />
    </Section>
  );
}

function Queues(): JSX.Element {
  const queues = signal<readonly string[]>(["默认队列", "夜间下载", "仅在充电时", "大文件"]);
  return (
    <ReorderList items={queues()} keyOf={(name) => name} labelOf={(name) => name} onReorder={(items) => queues.set(items)}>
      {(name, index) => <Row title={name()} description={index() === 0 ? "最先开始" : undefined} />}
    </ReorderList>
  );
}

function ClosableBanner(): JSX.Element {
  const closed = signal(false);
  return (
    <If when={!closed()}>
      <Banner
        tone="warning"
        title="主机版本较旧"
        message="应用 0.9.2,主机 0.8.0。更新主机后才能修改设置。"
        actions={[{ label: "更新主机", icon: "download", onPress: () => {} }]}
        onClose={() => closed.set(true)}
      />
    </If>
  );
}

function Options(): JSX.Element {
  const open = signal(false);
  return (
    <Disclosure title="更多选项" summary="已改 2 项" open={open()} onOpenChange={(next) => open.set(next)}>
      <Card>
        <Row title="线程" value="16" accessory="menu" onPress={() => {}} />
        <Row title="计划时间" value="今晚 23:00" onPress={() => {}} />
      </Card>
    </Disclosure>
  );
}
