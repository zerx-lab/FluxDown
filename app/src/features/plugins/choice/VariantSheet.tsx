// 插件给出的多个清晰度 / 来源，选一个下载。划走是稍后再选；取消让任务暂停，下次开始时重新问。
import type { JSX } from "nsh";
import { signal } from "nsh";
import { fmt, t } from "../../../i18n";
import type { ResolveVariantOptionDto } from "../../../shared/protocol";
import { type SelectionRequest, type SheetControl, toast } from "../../../shell";
import { Card, Sheet } from "../../../ui";
import { answer, explainClosing, isSubmitted } from "../../selection/answer";
import { AnswerBar, ChoiceRow, TaskLine } from "../../selection/parts";
import { oneLine } from "../view/text";

const nameOf = (option: ResolveVariantOptionDto): string =>
  oneLine(option.label) || oneLine(option.container) || t("appQualityUnknown", { n: option.index + 1 });

const detailOf = ({ container, width, height, totalBytes }: ResolveVariantOptionDto): string | undefined =>
  [oneLine(container), width > 0 && height > 0 ? `${width} × ${height}` : "", totalBytes > 0 ? fmt.bytes(totalBytes) : ""]
    .filter(Boolean)
    .join(" · ") || undefined;

export function VariantSheet(props: { requests: readonly SelectionRequest<"variant">[]; sheet: SheetControl }): JSX.Element {
  const request = props.requests[0]!;
  const sheet = explainClosing(props.sheet, () => props.requests);
  const options = request.kind.options;
  const preset = request.defaultChoice.kind === "variant" ? request.defaultChoice.index : undefined;
  const fallback = options.find(({ index }) => index === preset) ?? options[0];
  const picked = signal<ResolveVariantOptionDto | undefined>(fallback);
  const error = signal<string | null>(null);

  const confirm = async () => {
    const option = picked();
    if (option === undefined) return;
    error.set(null);
    error.set((await answer([request], () => ({ kind: "variant", index: option.index }))).error);
  };
  const cancel = async () => {
    error.set(null);
    const result = await answer([request], () => ({ kind: "cancelled" }));
    error.set(result.error);
    if (result.error === null && result.gone.length === 0) toast.show({ text: t("mobileSelectionCancelled") });
  };
  const name = (option: ResolveVariantOptionDto | undefined) => (option === undefined ? "" : nameOf(option));

  return (
    <Sheet
      {...sheet}
      title={t("resolveVariantTitle")}
      footer={
        <AnswerBar
          label={t("appQualityDownload", { quality: name(picked()) })}
          busy={isSubmitted(request.requestId)}
          disabled={picked() === undefined}
          error={error()}
          onConfirm={() => void confirm()}
          deadline={request}
          countdown={(seconds) => t("appQualityAuto", { seconds, quality: name(fallback) })}
          cancel={{ label: t("cancel"), hint: t("fileConflictCancelHint"), onPress: () => void cancel() }}
        />
      }
      testID="variant-sheet"
    >
      <TaskLine taskId={request.taskId} />
      <Card>
        <Each of={options} key={(option) => option.index}>
          {(option, index) => (
            <ChoiceRow
              title={name(option())}
              titleLines={2}
              detail={detailOf(option())}
              selected={picked()?.index === option().index}
              disabled={isSubmitted(request.requestId)}
              divided={index() > 0}
              onSelect={() => picked.set(option())}
              testID={`variant-${option().index}`}
            />
          )}
        </Each>
      </Card>
    </Sheet>
  );
}
