// HLS 画质。主机不接受取消，划走就是稍后再选。
import type { JSX } from "nsh";
import { signal } from "nsh";
import { t } from "../../i18n";
import type { HlsQualityOptionDto } from "../../shared/protocol";
import type { SelectionRequest, SheetControl } from "../../shell";
import { Card, Sheet } from "../../ui";
import { answer, explainClosing, isSubmitted } from "./answer";
import { AnswerBar, ChoiceRow, TaskLine } from "./parts";

/** 从高到低；同样的分辨率按码率。 */
export function sortQualities(options: readonly HlsQualityOptionDto[]): HlsQualityOptionDto[] {
  return [...options].sort((a, b) => b.height - a.height || b.width - a.width || b.bandwidth - a.bandwidth);
}

const bitrate = (option: HlsQualityOptionDto): string =>
  option.bandwidth > 0 ? t("mobileKbps", { n: Math.round(option.bandwidth / 1000) }) : "";

/** 通用叫法；同一高度有几种码率时带上码率区分，没有分辨率时只有码率。 */
export function qualityName(option: HlsQualityOptionDto, options: readonly HlsQualityOptionDto[]): string {
  if (option.height <= 0) return bitrate(option) || t("appQualityUnknown", { n: option.index + 1 });
  const name = `${option.height}p`;
  const repeated = options.some((other) => other.index !== option.index && other.height === option.height);
  return repeated && option.bandwidth > 0 ? `${name} · ${bitrate(option)}` : name;
}

function qualityDetail(option: HlsQualityOptionDto): string | undefined {
  if (option.height <= 0) return undefined;
  return [option.width > 0 ? `${option.width} × ${option.height}` : "", bitrate(option)].filter(Boolean).join(" · ") || undefined;
}

export function QualitySheet(props: { requests: readonly SelectionRequest<"hls">[]; sheet: SheetControl }): JSX.Element {
  const request = props.requests[0]!;
  const sheet = explainClosing(props.sheet, () => props.requests);
  const options = sortQualities(request.kind.options);
  const preset = request.defaultChoice.kind === "hls" ? request.defaultChoice.index : undefined;
  const fallback = options.find(({ index }) => index === preset) ?? options[0];
  const picked = signal<HlsQualityOptionDto | undefined>(fallback);
  const error = signal<string | null>(null);

  const confirm = async () => {
    const option = picked();
    if (option === undefined) return;
    error.set(null);
    error.set((await answer([request], () => ({ kind: "hls", index: option.index }))).error);
  };
  const name = (option: HlsQualityOptionDto | undefined) => (option === undefined ? "" : qualityName(option, options));

  return (
    <Sheet
      {...sheet}
      title={t("hlsQualityTitle")}
      footer={
        <AnswerBar
          label={t("appQualityDownload", { quality: name(picked()) })}
          busy={isSubmitted(request.requestId)}
          disabled={picked() === undefined}
          error={error()}
          onConfirm={() => void confirm()}
          deadline={request}
          countdown={(seconds) => t("appQualityAuto", { seconds, quality: name(fallback) })}
        />
      }
    >
      <TaskLine taskId={request.taskId} kind="video" />
      <Card>
        <Each of={options} key={(option) => option.index}>
          {(option, index) => (
            <ChoiceRow
              title={name(option())}
              detail={qualityDetail(option())}
              badge={index() === 0 && options.length > 1 ? t("mobileQualityBest") : undefined}
              selected={picked()?.index === option().index}
              disabled={isSubmitted(request.requestId)}
              divided={index() > 0}
              onSelect={() => picked.set(option())}
              testID={`quality-${option().index}`}
            />
          )}
        </Each>
      </Card>
    </Sheet>
  );
}
