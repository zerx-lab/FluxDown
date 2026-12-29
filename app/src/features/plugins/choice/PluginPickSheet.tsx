// 多个插件都能处理同一个链接时选一个，可记住给这个网站用。划走是稍后再选；取消让任务暂停，下次开始时重新问。
import type { JSX } from "nsh";
import { signal, View } from "nsh";
import { t } from "../../../i18n";
import { buildPluginOutcome, candidateTitle, defaultPluginIdentity } from "../../../shared/links";
import { type SelectionRequest, type SheetControl, toast } from "../../../shell";
import { session } from "../../../store";
import { Card, Checkbox, Sheet, Text } from "../../../ui";
import { answer, explainClosing, isSubmitted } from "../../selection/answer";
import { AnswerBar, ChoiceRow, TaskLine } from "../../selection/parts";
import { oneLine } from "../view/text";

export function PluginPickSheet(props: { requests: readonly SelectionRequest<"plugin">[]; sheet: SheetControl }): JSX.Element {
  const request = props.requests[0]!;
  const sheet = explainClosing(props.sheet, () => props.requests);
  const { candidates, url } = request.kind;
  const site = oneLine(request.kind.site);
  const fallback = defaultPluginIdentity(request, candidates);
  const picked = signal(fallback);
  const remember = signal(false);
  const error = signal<string | null>(null);
  const busy = () => isSubmitted(request.requestId);

  const confirm = async () => {
    const outcome = buildPluginOutcome(picked(), remember(), candidates);
    if (outcome === null) return;
    error.set(null);
    error.set((await answer([request], () => outcome)).error);
  };
  const cancel = async () => {
    error.set(null);
    const result = await answer([request], () => ({ kind: "cancelled" }));
    error.set(result.error);
    if (result.error === null && result.gone.length === 0) toast.show({ text: t("mobileSelectionCancelled") });
  };

  return (
    <Sheet
      {...sheet}
      title={t("pluginChoiceTitle")}
      footer={
        <AnswerBar
          label={t("pluginChoiceConfirm")}
          busy={busy()}
          disabled={candidates.length === 0}
          error={error()}
          onConfirm={() => void confirm()}
          deadline={request}
          countdown={(seconds) => t("selectionAutoDefaultIn", { seconds })}
          cancel={{ label: t("cancel"), hint: t("fileConflictCancelHint"), onPress: () => void cancel() }}
        />
      }
      testID="plugin-choice-sheet"
    >
      <TaskLine taskId={request.taskId} />
      <View class="gap-1">
        <Text>{t("pluginChoiceDesc", { count: candidates.length, site })}</Text>
        <Text variant="meta" tone="muted" lines={1} ellipsis="middle">
          {oneLine(url)}
        </Text>
      </View>
      <Card>
        <Each of={candidates} key={(candidate) => candidate.identity}>
          {(candidate, index) => (
            <ChoiceRow
              title={oneLine(candidateTitle(candidate()))}
              titleLines={2}
              detail={[`v${oneLine(candidate().version)} · ${candidate().identity}`, oneLine(candidate().description)]
                .filter(Boolean)
                .join("\n")}
              detailLines={3}
              badge={candidate().identity === fallback ? t("pluginChoiceDefaultBadge") : undefined}
              selected={picked() === candidate().identity}
              disabled={busy()}
              divided={index() > 0}
              onSelect={() => picked.set(candidate().identity)}
              testID={`plugin-choice-${candidate().identity}`}
            />
          )}
        </Each>
      </Card>
      <View class="gap-0.5">
        <Checkbox
          checked={remember()}
          label={t("pluginChoiceRemember", { site })}
          disabled={busy() || session.readonly()}
          onChange={(checked) => remember.set(checked)}
          testID="plugin-choice-remember"
        />
        <Text variant="meta" tone="muted">
          {t("appPluginChoiceRememberHint")}
        </Text>
      </View>
    </Sheet>
  );
}
