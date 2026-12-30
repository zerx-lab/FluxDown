// 点一下复制的只读字段。
import type { JSX } from "nsh";
import { announce, effect, signal, untracked } from "nsh";
import { native } from "../../bridge";
import { t } from "../../i18n";
import { reasonOf } from "../../shell";
import { Row } from "../../ui";

/** 「已复制」在行上停留的时间。 */
const COPIED_MS = 3000;

/** 结果写在行上：它常在面板里，提示条要等面板关掉才出现。 */
export function CopyRow(props: { title: string; value: string }): JSX.Element {
  /** 复制过的内容；换了内容就不再显示「已复制」。 */
  const copied = signal<string | null>(null);
  const failure = signal<string | null>(null);
  effect(() => {
    if (copied() === null) return;
    const timer = setTimeout(() => copied.set(null), COPIED_MS);
    return () => clearTimeout(timer);
  });
  const done = () => copied() === props.value;
  const copy = async () => {
    const value = untracked(() => props.value);
    failure.set(null);
    try {
      await native.clipboard.write({ text: value });
    } catch (error) {
      failure.set(reasonOf(error));
      return;
    }
    copied.set(value);
    announce(t("appGroupCopied"));
  };
  return (
    <Row
      title={props.title}
      value={done() ? t("appGroupCopied") : undefined}
      description={props.value}
      error={failure()}
      accessory={done() ? "check" : "copy"}
      accessibilityHint={t("webCopy")}
      onPress={() => void copy()}
    />
  );
}
