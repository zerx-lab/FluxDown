// 媒体工具界面：同一份 bundle 在电脑、网页与手机上运行。工作都在 `main.ts` 里做，
// 这里只显示状态；有工作在进行时每秒取一次进度。
import { cleanup, horizontalSizeClass, type JSX, Scroll, signal, Text, View } from "nsh";
import { invoke, locale, mountView, toast } from "fluxdown-plugin-sdk/nsh";
import { Alert, Badge, Button, Input, Spinner, theme } from "fluxdown-plugin-sdk/nsh/ui";
import type { Job, Progress, State, Target } from "../shared";

const ZH = {
  link: "从网页下载",
  placeholder: "粘贴视频或音频页面的链接",
  look: "解析",
  looking: "正在解析…",
  download: "下载",
  started: "已开始下载",
  expired: "解析结果已过期，请重新解析",
  none: "没有能直接下载的格式",
  convert: "转换已下载的文件",
  empty: "还没有下载好的音视频",
  jobs: "转换记录",
  running: "转换中",
  done: "已完成",
  failed: "失败",
  missing: (names: string) => `这台主机没有 ${names}，部分功能不可用。安装方法见「插件」设置里的「外部组件」。`,
};
const EN: typeof ZH = {
  link: "Download from a page",
  placeholder: "Paste the link of a video or audio page",
  look: "Look up",
  looking: "Looking up…",
  download: "Download",
  started: "Download started",
  expired: "This result has expired. Look the link up again.",
  none: "No format can be downloaded directly",
  convert: "Convert finished downloads",
  empty: "No finished audio or video yet",
  jobs: "Conversions",
  running: "Converting",
  done: "Done",
  failed: "Failed",
  missing: (names: string) => `This host has no ${names}, so some features are unavailable. See External components in the plugin settings.`,
};
const t = () => (locale().startsWith("zh") ? ZH : EN);

function MediaTools() {
  const state = signal<State | null>(null);
  const url = signal("");
  const busy = () => {
    const current = state();
    return current !== null && (current.downloads > 0 || current.lookup?.state === "running" || current.jobs.some((job) => job.state === "running"));
  };

  const run = async (work: () => Promise<unknown>) => {
    try {
      await work();
    } catch (error) {
      toast("error", error instanceof Error ? error.message : String(error));
    }
  };
  const load = () => run(async () => state.set(await invoke<State>("state")));
  void load();
  // 断线期间每次都会失败：只提示第一次，恢复后接着更新。
  let failing = false;
  const poll = async () => {
    try {
      const progress = await invoke<Progress>("progress");
      failing = false;
      const current = state();
      if (current === null) return;
      state.set({ ...current, ...progress });
      // 有下载结束：列表里可能多了一个文件。
      if (progress.downloads < current.downloads) await load();
    } catch (error) {
      if (!failing) toast("error", error instanceof Error ? error.message : String(error));
      failing = true;
    }
  };
  const timer = setInterval(() => {
    if (busy()) void poll();
  }, 1000);
  cleanup(() => clearInterval(timer));

  const look = () => {
    const link = url().trim();
    if (link === "") return;
    void run(async () => {
      await invoke("look", link);
      await load();
    });
  };
  const convert = (taskId: string, target: Target) =>
    void run(async () => {
      await invoke("convert", { taskId, target });
      await load();
    });
  const missing = () => {
    const current = state();
    if (current === null) return null;
    const names = [current.ffmpeg ? null : "FFmpeg", current.ytdlp ? null : "yt-dlp"].filter((name) => name !== null);
    return names.length === 0 ? null : names.join(" / ");
  };

  return (
    <Scroll
      style={{ flexGrow: 1, flexShrink: 1, flexBasis: 0, minHeight: 0, alignSelf: "stretch" }}
      contentStyle={{ padding: theme().space.lg, gap: theme().space.xl, paddingBottom: "env(safe-area-inset-bottom, 16px)" }}
      keyboardShouldPersistTaps="handled"
    >
      <If when={missing()}>{(names) => <Alert tone="warning" text={t().missing(names())} testID="missing" />}</If>

      <Section title={t().link}>
        <View style={{ flexDirection: horizontalSizeClass() === "compact" ? "column" : "row", gap: theme().space.sm }}>
          <View style={horizontalSizeClass() === "compact" ? {} : { flexGrow: 1, flexShrink: 1, flexBasis: 0 }}>
            <Input
              value={url()}
              onChange={(value) => url.set(value)}
              onSubmit={look}
              placeholder={t().placeholder}
              accessibilityLabel={t().link}
              testID="url"
            />
          </View>
          <Button
            label={t().look}
            variant="primary"
            disabled={url().trim() === "" || state()?.ytdlp !== true || state()?.lookup?.state === "running"}
            onPress={look}
          />
        </View>
        <If when={state()?.lookup}>
          {(lookup) => (
            <View style={{ gap: theme().space.sm }}>
              <If when={lookup().state === "running"}>
                <View style={{ flexDirection: "row", alignItems: "center", gap: theme().space.sm }}>
                  <Spinner />
                  <Muted>{t().looking}</Muted>
                </View>
              </If>
              <If when={lookup().state === "failed"}>
                <Alert tone="danger" text={lookup().message} testID="lookup-error" />
              </If>
              <If when={lookup().state === "done"}>
                <Text style={{ ...theme().text.sm, fontWeight: "600", color: theme().color.foreground }}>{lookup().title}</Text>
                <If when={lookup().formats.length === 0}>
                  <Muted>{t().none}</Muted>
                </If>
                <Each of={lookup().formats} key={(format) => format.id}>
                  {(format) => (
                    <Line text={format().label}>
                      <Button
                        label={t().download}
                        size="sm"
                        onPress={() =>
                          void run(async () => {
                            try {
                              await invoke("download", format().id);
                              toast("success", t().started);
                            } catch (error) {
                              // 脚本闲置几分钟后被回收，解析结果随之丢失。
                              if (!(error instanceof Error) || error.message !== "expired") throw error;
                              toast("warning", t().expired);
                            }
                            await load();
                          })
                        }
                      />
                    </Line>
                  )}
                </Each>
              </If>
            </View>
          )}
        </If>
      </Section>

      <If when={(state()?.jobs.length ?? 0) > 0}>
        <Section title={t().jobs}>
          <Each of={state()?.jobs ?? []} key={(job) => job.id}>
            {(job) => (
              <View style={{ gap: theme().space.xxs }}>
                <Line text={job().output}>
                  <Badge text={t()[job().state]} color={jobColor(job())} />
                </Line>
                <If when={job().message !== ""}>
                  <Muted>{job().message}</Muted>
                </If>
              </View>
            )}
          </Each>
        </Section>
      </If>

      <Section title={t().convert}>
        <If when={state()?.media.length === 0}>
          <Muted>{t().empty}</Muted>
        </If>
        <Each of={state()?.media ?? []} key={(item) => item.taskId}>
          {(item) => (
            <Line text={item().name}>
              <Button label="MP3" size="sm" disabled={state()?.ffmpeg !== true} onPress={() => convert(item().taskId, "mp3")} />
              <Button label="MP4" size="sm" disabled={state()?.ffmpeg !== true} onPress={() => convert(item().taskId, "mp4")} />
            </Line>
          )}
        </Each>
      </Section>
    </Scroll>
  );
}

const jobColor = (job: Job) =>
  ({ running: theme().color.primary, done: theme().color.success, failed: theme().color.destructive })[job.state];

function Section(props: { title: string; children: JSX.Element }) {
  return (
    <View style={{ gap: theme().space.sm }}>
      <Text style={{ ...theme().text.lg, fontWeight: "600", color: theme().color.foreground }}>{props.title}</Text>
      {props.children}
    </View>
  );
}

/** 左边文字，右边操作；窄屏上文字换行，操作不被挤出。 */
function Line(props: { text: string; children: JSX.Element }) {
  return (
    <View style={{ flexDirection: "row", alignItems: "center", gap: theme().space.sm }}>
      <Text style={{ ...theme().text.sm, flexGrow: 1, flexShrink: 1, flexBasis: 0, color: theme().color.foreground }}>{props.text}</Text>
      {props.children}
    </View>
  );
}

function Muted(props: { children: JSX.Element }) {
  return <Text style={{ ...theme().text.sm, color: theme().color.mutedForeground }}>{props.children}</Text>;
}

mountView(() => <MediaTools />);
