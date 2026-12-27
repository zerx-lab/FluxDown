// 已完成文件的校验：一行写明结论（未核对、核对中、通过、不通过），点开再粘贴官方哈希核对，或只计算。
import type { JSX } from "nsh";
import { batch, computed, untracked, View } from "nsh";
import { type MessageKey, t } from "../../i18n";
import { fileHashDisplay, fileHashMatchesChecksum, HASH_ALGORITHM_LABELS } from "../../shared/files";
import { HASH_ALGORITHMS } from "../../shared/protocol";
import { PasteButton, usePageHost, usePageState } from "../../shell";
import { animateNextUpdate } from "../../theme";
import { Button, Field, Icon, type IconName, Row, Section, Segmented, Spinner, type TextTone } from "../../ui";
import { FieldRow } from "./fields";
import type { TaskFacts } from "./scope";
import { type Check, checkOf, type HashAlgorithm, lengthOf, parseExpected, runCheck, validExpected } from "./verify";

interface Verdict {
  icon: IconName | null;
  tone: TextTone;
  text: string;
}

const unchecked = (): Verdict => ({ icon: "shield-check", tone: "muted", text: t("appHashUnchecked") });

/** `matches` 为 null：没有期望值，或算法不同，比不了。 */
function compared(matches: boolean | null, passed: MessageKey): Verdict | null {
  if (matches === null) return null;
  return matches
    ? { icon: "circle-check", tone: "success", text: t(passed) }
    : { icon: "circle-x", tone: "destructive", text: t("appHashNotPassed") };
}

function verdictOf(check: Check | undefined, facts: TaskFacts): Verdict {
  switch (check?.kind) {
    case "running":
      return { icon: null, tone: "default", text: t("appHashReading") };
    case "lost":
      return { icon: "circle-alert", tone: "warning", text: t("appHashLost") };
    case "failed":
      return { icon: "circle-alert", tone: "destructive", text: check.reason };
    case "done": {
      // 只计算时，任务自己带的期望值也要比一次。
      const matches =
        check.expected === null ? fileHashMatchesChecksum(check.result.fileHash, facts.checksum) : check.result.matches === true;
      return compared(matches, "appHashPassed") ?? { icon: "info", tone: "muted", text: t("appHashComputed") };
    }
    default:
      return compared(fileHashMatchesChecksum(facts.fileHash, facts.checksum), "appHashPassedOnDone") ?? unchecked();
  }
}

export function HashCheck(props: { facts: TaskFacts }): JSX.Element {
  const host = usePageHost();
  const check = computed(() => checkOf(host, props.facts));
  const settled = () => {
    const current = check();
    return current?.kind === "done" ? current : null;
  };
  /** 没动过输入框时为 null，显示上次核对用的值。只用来核对，不必保存，离开时不问。 */
  const typed = usePageState<string | null>("hash.expected", () => null);
  const expected = () => typed() ?? settled()?.expected ?? "";
  const algorithm = usePageState<HashAlgorithm>("hash.algorithm", () => "sha256");
  const parsed = computed(() => parseExpected(expected(), algorithm()));
  const empty = () => expected().trim() === "";
  const valid = () => validExpected(parsed());
  const running = () => check()?.kind === "running";
  /** 输入了一个还没核对过的期望值：先前的结论说的不是它。 */
  const pending = () => !empty() && settled()?.expected !== parsed().hex.toLowerCase();
  const verdict = computed(() => {
    const current = check();
    const idle = current === undefined || current.kind === "done";
    return idle && pending() ? unchecked() : verdictOf(current, props.facts);
  });
  const hint = () => {
    if (empty()) return undefined;
    const { algorithm: chosen, detected } = parsed();
    if (!valid()) return t("fileHashExpectedInvalid", { length: lengthOf(chosen) });
    return detected ? t("appHashRecognized", { name: HASH_ALGORITHM_LABELS[chosen] ?? chosen }) : undefined;
  };
  const actual = computed(() => fileHashDisplay(settled()?.result.fileHash ?? props.facts.fileHash));
  const type = (value: string) => {
    const next = parseExpected(value, untracked(algorithm));
    batch(() => {
      typed.set(value);
      algorithm.set(next.algorithm);
    });
  };
  const start = () => {
    const { algorithm: chosen, hex } = untracked(parsed);
    void runCheck(host, untracked(() => props.facts), chosen, untracked(empty) ? null : hex.toLowerCase());
  };
  const open = usePageState("hash.open", () => false);
  const toggle = () => {
    animateNextUpdate();
    open.update((shown) => !shown);
  };

  return (
    <Section title={t("appHashTitle")}>
      <View accessibilityLiveRegion="polite">
        <Row
          leading={
            <If when={verdict().icon} else={<Spinner size={24} tone="muted" accessibilityLabel={null} />}>
              {(icon) => <Icon name={icon()} size={24} tone={verdict().tone === "default" ? "muted" : verdict().tone} />}
            </If>
          }
          title={verdict().text}
          expanded={open()}
          onPress={toggle}
          testID="task-hash"
        />
      </View>
      <If when={open()}>
        <View class="gap-3 px-4 pb-4 pt-1">
          <Field
            label={t("fileHashExpected")}
            kind="code"
            placeholder={t("appHashPlaceholder")}
            value={expected()}
            onChange={type}
            hint={hint()}
            readOnly={running()}
            trailing={<PasteButton onPaste={(text) => type(text.trim())} />}
            testID="task-hash-input"
          />
          <Segmented
            accessibilityLabel={t("hashAlgorithm")}
            options={HASH_ALGORITHMS.map((key) => ({ key, label: HASH_ALGORITHM_LABELS[key] ?? key }))}
            selected={parsed().algorithm}
            onSelect={(key) => algorithm.set(key)}
            disabled={running() || parsed().detected}
          />
          <Button
            block
            variant="secondary"
            icon="shield-check"
            label={t(empty() ? "appHashCompute" : "fileHashVerify")}
            busy={running()}
            disabled={host.data.readonly() || (!empty() && !valid())}
            onPress={start}
            testID="task-hash-run"
          />
        </View>
      </If>
      <If when={actual()}>
        {(hash) => <FieldRow title={t("appHashActual", { name: hash().label })} description={hash().hex} copy={hash().hex} testID="task-hash-actual" />}
      </If>
    </Section>
  );
}
