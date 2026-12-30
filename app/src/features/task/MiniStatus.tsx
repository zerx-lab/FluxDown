// 不在概况时，分段下面的一条进度：看连接、文件或日志的同时也看得到走到哪、多快。点按回到概况。
import type { JSX } from "nsh";
import { View } from "nsh";
import { fmt, t } from "../../i18n";
import { isRecording } from "../../shared/downloads";
import { usePageHost } from "../../shell";
import { Card, FlowTrack, isLargeText, Text } from "../../ui";
import { flowStateOf, hasProgress, miniText, progressOf } from "./model";

export function MiniStatus(props: { taskId: string; onPress: () => void }): JSX.Element {
  const { data } = usePageHost();
  const runtime = () => data.taskRuntime(props.taskId);
  const shown = () => {
    const view = data.taskView(props.taskId);
    return view !== undefined && hasProgress(view, runtime()) ? view : null;
  };
  return (
    <If when={shown()}>
      {(view) => {
        const text = () => isRecording(view()) ? `${t("liveRecording")} · ${miniText(view(), runtime())}` : miniText(view(), runtime());
        const left = () => (view().state === "downloading" && !isRecording(view()) && !data.readonly() ? view().etaSeconds : null);
        return (
          <Card onPress={() => props.onPress()} accessibilityLabel={text()} testID="task-mini">
            <View class="gap-1.5 px-4 py-2.5">
              <View class="flex-row items-center justify-between gap-3">
                <Text variant="meta" weight="medium" numeric lines={1} class="min-w-0 shrink">
                  {text()}
                </Text>
                {/* 大字号一行放不下两句，剩余时间在概况里看。 */}
                <If when={isLargeText() ? null : left()}>
                  {(seconds) => (
                    <Text variant="meta" tone="muted" numeric lines={1}>
                      {t("appTaskRemaining", { time: fmt.eta(seconds()) })}
                    </Text>
                  )}
                </If>
              </View>
              <FlowTrack
                variant="slim"
                id={view().taskId}
                value={progressOf(view(), runtime())}
                totalBytes={view().sizeBytes > 0 ? view().sizeBytes : undefined}
                segments={runtime()?.segments}
                state={flowStateOf(view())}
                accessibilityLabel={t("appTaskProgressLabel", { name: view().name })}
              />
            </View>
          </Card>
        );
      }}
    </If>
  );
}
