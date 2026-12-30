// 陈列：传输。流线的各种状态、详情页头部的几件、速度曲线与普通进度线。
import type { JSX } from "nsh";
import { signal, View } from "nsh";
import { animateNextUpdate } from "../../theme";
import {
  Arrival,
  Button,
  Card,
  FileIcon,
  FileTile,
  type FlowState,
  FlowTrack,
  MetricNumber,
  ProgressLine,
  RoundButton,
  Row,
  Section,
  SpeedSparkline,
  SpeedStrip,
  Stats,
  Text,
} from "../index";
import { bytes, createDownload, createSpeed, GB, MB, playing, type SampleDownload } from "./sample";

export function TransferGallery(): JSX.Element {
  const speed = createSpeed();
  const ubuntu = createDownload(4.6 * GB, 8, 8, 16);
  const archive = createDownload(1.2 * GB, 16, 6, 30);
  const huge = createDownload(38 * GB, 640, 24, 40);
  const now = () => speed()[speed().length - 1];
  const bits = signal(false);
  const metric = () => (bits() ? { value: ((now() * 8) / 1e6).toFixed(1), unit: "Mbps" } : { value: (now() / MB).toFixed(1), unit: "MB/s" });
  return (
    <>
      <Section title="传输面板" description="点速度切换 MB/s 与 Mbps。" testID="gallery-panel">
        <View class="gap-4 p-4">
          <View class="flex-row items-center gap-4">
            <MetricNumber
              value={metric().value}
              unit={metric().unit}
              onPress={() => bits.update((on) => !on)}
              accessibilityHint="切换速度单位"
            />
            <SpeedSparkline samples={speed()} />
          </View>
          <View class="flex-row items-center justify-between gap-3">
            <Text variant="meta" tone="muted" numeric class="shrink">
              3 个任务 · 约 12 分钟 · 上传 1.2 MB/s
            </Text>
            <Button
              variant="secondary"
              size="sm"
              icon={playing() ? "pause" : "play"}
              label={playing() ? "暂停样例" : "继续样例"}
              onPress={() => playing.update((on) => !on)}
            />
          </View>
          <Transfer name="ubuntu-26.04-desktop-arm64.iso" download={ubuntu} />
          <Transfer name="2026 年第四季度运营数据与原始日志备份（完整版）.tar.zst" download={archive} />
          <Transfer name="dataset-640-segments.parquet" download={huge} />
        </View>
      </Section>

      <Changes />

      <Section title="流线的状态" testID="gallery-flow">
        <View class="gap-5 p-4">
          <StateLine label="传输中，8 段" state="running" download={ubuntu} />
          <StateLine label="传输中，640 段合并绘制" state="running" download={huge} />
          <StateLine label="排队、准备、校验" state="waiting" download={archive} />
          <StateLine label="已暂停" state="paused" download={archive} />
          <StateLine label="失败" state="failed" download={archive} />
          <StateLine label="已完成" state="done" download={archive} />
          <View class="gap-2">
            <Text variant="meta">没有分段信息</Text>
            <FlowTrack value={ubuntu.value()} state="running" accessibilityLabel="没有分段信息的进度" />
          </View>
          <View class="gap-2">
            <Text variant="meta">总大小未知</Text>
            <FlowTrack value={null} state="running" accessibilityLabel="大小未知的进度" />
          </View>
        </View>
      </Section>

      <Section title="详情页的流线" description="高 16 的玻璃管，只在详情页头部用。" plain testID="gallery-bar">
        <Card padding="md">
          <Text variant="meta" tone="muted">
            8 段
          </Text>
          <FlowTrack
            variant="bar"
            value={ubuntu.value()}
            totalBytes={ubuntu.totalBytes}
            segments={ubuntu.segments()}
            state="running"
            accessibilityLabel="ubuntu 的分段进度"
          />
          <Text variant="meta" tone="muted">
            640 段
          </Text>
          <FlowTrack
            variant="bar"
            value={huge.value()}
            totalBytes={huge.totalBytes}
            segments={huge.segments()}
            state="running"
            accessibilityLabel="dataset 的分段进度"
          />
        </Card>
      </Section>

      <Section title="数值与卡片底部的曲线" testID="gallery-speed">
        <View class="p-4">
          <Stats
            items={[
              { key: "average", label: "平均速度", value: "8.2 MB/s" },
              { key: "peak", label: "峰值速度", value: "12.4 MB/s" },
              { key: "elapsed", label: "用时", value: "1 小时 5 分钟" },
            ]}
          />
        </View>
        <SpeedStrip samples={speed()} limit={12 * MB} accessibilityLabel={`当前 ${bytes(now())}/s，限速 12 MB/s`} />
      </Section>

      <Section title="文件图标块" description="一页最多一个，底色按文件大类。" testID="gallery-tiles">
        <View class="flex-row flex-wrap gap-4 p-4">
          <FileTile name="movie.mkv" />
          <FileTile name="song.flac" />
          <FileTile name="photo.jpg" badge="success" />
          <FileTile name="report.pdf" badge="paused" />
          <FileTile name="backup.zip" badge="error" />
          <FileTile name="setup.exe" />
          <FileTile name="LICENSE" />
        </View>
      </Section>

      <Section title="普通进度线" description="更新、导出与容量，不用流线。" testID="gallery-progress">
        <View class="gap-4 p-4">
          <ProgressLine value={0.42} accessibilityLabel="正在下载更新" />
          <ProgressLine value={null} accessibilityLabel="正在连接" />
          <ProgressLine value={0.91} tone="warning" accessibilityLabel="存储空间已用" />
          <ProgressLine value={0.99} tone="error" accessibilityLabel="存储空间已用" />
        </View>
      </Section>
    </>
  );
}

/** 新任务进入与完成后移走；只有这类变化才有过渡。 */
function Changes(): JSX.Element {
  const names = signal<readonly { key: number; fresh: boolean }[]>([
    { key: 1, fresh: false },
    { key: 2, fresh: false },
  ]);
  let last = 2;
  return (
    <Section
      title="新任务与完成"
      action={
        <Button
          variant="ghost"
          size="sm"
          icon="plus"
          label="加一个"
          onPress={() => {
            last += 1;
            animateNextUpdate();
            names.update((all) => [{ key: last, fresh: true }, ...all]);
          }}
        />
      }
      testID="gallery-changes"
    >
      <Each of={names()} key={(item) => item.key}>
        {(item) => (
          <Arrival fresh={item().fresh}>
            <Row
              title={`任务 ${item().key}`}
              description="点按表示完成，这一行会移走"
              accessory="none"
              onPress={() => {
                const { key } = item();
                animateNextUpdate();
                names.update((all) => all.filter((other) => other.key !== key));
              }}
            />
          </Arrival>
        )}
      </Each>
    </Section>
  );
}

function Transfer(props: { name: string; download: SampleDownload }): JSX.Element {
  const done = () => props.download.value() * props.download.totalBytes;
  return (
    <View class="gap-2">
      <View class="flex-row items-center gap-3">
        <FileIcon name={props.name} />
        <View class="min-w-0 flex-1 gap-0.5">
          <Text variant="body-strong" lines={1} ellipsis="middle">
            {props.name}
          </Text>
          <Text variant="meta" tone="muted" numeric lines={2}>
            {`${bytes(done())} / ${bytes(props.download.totalBytes)} · ${bytes(props.download.speed())}/s`}
          </Text>
        </View>
        <RoundButton icon="pause" label={`暂停 ${props.name}`} />
      </View>
      <FlowTrack
        value={props.download.value()}
        totalBytes={props.download.totalBytes}
        segments={props.download.segments()}
        state="running"
        accessibilityLabel={`${props.name} 的进度`}
      />
    </View>
  );
}

function StateLine(props: { label: string; state: FlowState; download: SampleDownload }): JSX.Element {
  return (
    <View class="gap-2">
      <Text variant="meta">{props.label}</Text>
      <FlowTrack
        value={props.download.value()}
        totalBytes={props.download.totalBytes}
        segments={props.download.segments()}
        state={props.state}
        accessibilityLabel={props.label}
      />
    </View>
  );
}
