/**
 * 分享本地规则到 FluxCloud 社区：标题 / 说明、可选的同站伙伴规则、样例与来源页面。
 * 请求经 background → 本机桌面端 → FluxCloud（桌面端须已登录）；FluxCloud 同步完成自动检查，
 * 不通过直接返回原因，通过后进入待审核。
 */
import type { JSX } from "preact";
import { useMemo, useRef, useState } from "preact/hooks";
import type { SniffShareFailure, SniffShareResult } from "@/background/protocol";
import type { SniffRuleV1 } from "@/rules/schema";
import { Badge } from "@/ui/components/Badge";
import { Button } from "@/ui/components/Button";
import { Modal } from "@/ui/components/Modal";
import { TextInput } from "@/ui/components/TextInput";
import { useT } from "@/ui/i18n";
import { logError } from "@/utils/error-log";
import { sendAction } from "@/utils/messaging";
import type { RuleTestCase } from "../../lib/local-rules";
import {
  BLOCKING_SHARE_CODES,
  SHARE_LIMITS,
  buildShareRequest,
  casesForShare,
  companionCandidates,
  prefillSamples,
  shareFailureText,
  titleValid,
} from "../../lib/rule-share";
import { Field } from "./RuleEditorModal";
import { ShareIssueList } from "./ShareIssues";
import { SHARE_STATUS_TONES, shareStatusLabels } from "./share-labels";
import type { SharesState } from "./useMyShares";

interface ShareRuleModalProps {
  /** 主规则（点了分享按钮的那条）。 */
  rule: SniffRuleV1;
  /** 全部本地规则：同站的可作为伙伴规则一起分享。 */
  allRules: SniffRuleV1[];
  /** 测试台里附加的测试用例：作为显式测试随分享发送，并预填样例。 */
  testCases: RuleTestCase[];
  /** 最近一次在测试台测试的页面地址：预填来源页面。 */
  testPage: string | undefined;
  /** 「我的分享」探针结果：已知走不通（远程模式 / 桌面端过旧）时事先说明。 */
  access: SharesState;
  /** 分享成功后刷新「我的分享」。 */
  onShared: () => void;
  onClose: () => void;
}

type Outcome = { kind: "failure"; failure: SniffShareFailure } | { kind: "done"; result: SniffShareResult } | null;

function startPage(testPage: string | undefined): string {
  return testPage !== undefined && /^https?:\/\//i.test(testPage) ? testPage : "";
}

export function ShareRuleModal(props: ShareRuleModalProps): JSX.Element {
  const t = useT();
  const { rule, allRules, testCases } = props;
  const [title, setTitle] = useState(rule.title || rule.id.replace(/^local\./, ""));
  const [description, setDescription] = useState("");
  const [companionIds, setCompanionIds] = useState<string[]>([]);
  const [pageUrl, setPageUrl] = useState(() => startPage(props.testPage));
  const [samplesText, setSamplesText] = useState(() => prefillSamples(testCases, [rule], props.testPage));
  // 用户改过样例后不再随伙伴规则的勾选重新预填。
  const samplesEdited = useRef(false);
  const [busy, setBusy] = useState(false);
  const [outcome, setOutcome] = useState<Outcome>(null);

  const companions = useMemo(() => companionCandidates(rule, allRules), [rule, allRules]);
  const selected = useMemo(() => [rule, ...companions.filter((c) => companionIds.includes(c.id))], [rule, companions, companionIds]);
  const attached = useMemo(() => casesForShare(testCases, new Set(selected.map((r) => r.id))), [testCases, selected]);

  const blocked =
    props.access.kind === "blocked" && Object.hasOwn(BLOCKING_SHARE_CODES, props.access.failure.code) ? props.access.failure : null;
  const signedOut = props.access.kind === "ready" && !props.access.signedIn;

  const toggleCompanion = (id: string, on: boolean) => {
    const next = on ? [...companionIds, id] : companionIds.filter((x) => x !== id);
    setCompanionIds(next);
    if (!samplesEdited.current) {
      const rules = [rule, ...companions.filter((c) => next.includes(c.id))];
      setSamplesText(prefillSamples(testCases, rules, props.testPage));
    }
  };

  const submit = async () => {
    const built = buildShareRequest({ rules: selected, title, description, samplesText, pageUrl, cases: testCases });
    if (!built.ok) {
      // 本地就能判定必败：不占用云端的每小时分享次数。
      setOutcome({ kind: "failure", failure: { ok: false, code: "sniff_rule_check_failed", message: "", issues: built.issues } });
      return;
    }
    setBusy(true);
    setOutcome(null);
    try {
      const reply = await sendAction<"sniffRuleShare">({ action: "sniffRuleShare", request: built.request });
      if (reply.ok) {
        setOutcome({ kind: "done", result: reply.data });
        props.onShared();
      } else {
        setOutcome({ kind: "failure", failure: reply });
      }
    } catch (e) {
      logError("[FluxDown Options] share sniff rule failed:", e);
      setOutcome({ kind: "failure", failure: { ok: false, code: "host_error", message: e instanceof Error ? e.message : String(e), issues: [] } });
    } finally {
      setBusy(false);
    }
  };

  if (outcome?.kind === "done") {
    const { share, warnings } = outcome.result;
    return (
      <Modal
        title={t("rules.share.title")}
        onClose={props.onClose}
        width={640}
        footer={
          <Button variant="primary" onClick={props.onClose}>
            {t("rules.share.close")}
          </Button>
        }
      >
        <div class="opt-form">
          <div class="opt-ok" role="status">
            <Badge tone={SHARE_STATUS_TONES[share.displayStatus]}>{shareStatusLabels()[share.displayStatus]}</Badge>{" "}
            {t("rules.share.done", { title: share.title })}
          </div>
          {warnings.length > 0 ? (
            <div class="opt-warn" role="status">
              <strong>{t("rules.share.warnings", { count: String(warnings.length) })}</strong>
              <ShareIssueList issues={warnings} rules={selected} />
            </div>
          ) : null}
        </div>
      </Modal>
    );
  }

  const failure = outcome?.kind === "failure" ? outcome.failure : null;
  return (
    <Modal
      title={t("rules.share.title")}
      onClose={props.onClose}
      width={640}
      footer={
        <>
          <Button onClick={props.onClose}>{t("options.cancel")}</Button>
          <Button variant="primary" disabled={busy || blocked !== null || !titleValid(title)} onClick={() => void submit()}>
            {busy ? t("rules.share.submitting") : t("rules.share.submit")}
          </Button>
        </>
      }
    >
      <div class="opt-form">
        <p class="opt-row-desc">{t("rules.share.intro")}</p>
        {blocked ? (
          <div class="opt-warn" role="alert">
            {shareFailureText(t, blocked)}
          </div>
        ) : null}
        {signedOut ? (
          <div class="opt-warn" role="status">
            {t("rules.share.signInHint")}
          </div>
        ) : null}
        {failure ? (
          <div class="opt-warn" role="alert">
            <strong>{shareFailureText(t, failure)}</strong>
            {failure.issues.length > 0 ? <ShareIssueList issues={failure.issues} rules={selected} /> : null}
          </div>
        ) : null}

        <Field label={t("rules.share.fieldTitle")} hint={t("rules.share.fieldTitleHint", { max: String(SHARE_LIMITS.title) })}>
          <TextInput value={title} placeholder={rule.title || rule.id} label={t("rules.share.fieldTitle")} onInput={setTitle} />
        </Field>
        <Field label={t("rules.share.fieldDescription")} hint={t("rules.share.fieldDescriptionHint", { max: String(SHARE_LIMITS.description) })}>
          <textarea
            class="opt-json opt-share-text"
            spellcheck={false}
            maxLength={SHARE_LIMITS.description}
            value={description}
            onInput={(e) => setDescription(e.currentTarget.value)}
          />
        </Field>

        {companions.length > 0 ? (
          <Field label={t("rules.share.fieldCompanions")} hint={t("rules.share.fieldCompanionsHint", { max: String(SHARE_LIMITS.rules) })}>
            <div class="opt-chips">
              {companions.map((c) => {
                const checked = companionIds.includes(c.id);
                return (
                  <label class="opt-chip" key={c.id} title={c.id}>
                    <input
                      type="checkbox"
                      checked={checked}
                      disabled={!checked && selected.length >= SHARE_LIMITS.rules}
                      onChange={(e) => toggleCompanion(c.id, e.currentTarget.checked)}
                    />
                    {c.title || c.id}
                  </label>
                );
              })}
            </div>
          </Field>
        ) : null}

        <Field label={t("rules.share.fieldPage")} hint={t("rules.share.fieldPageHint")}>
          <TextInput type="url" value={pageUrl} placeholder="https://example.com/watch/1" label={t("rules.share.fieldPage")} onInput={setPageUrl} />
        </Field>
        <Field label={t("rules.share.fieldSamples")} hint={t("rules.share.fieldSamplesHint", { max: String(SHARE_LIMITS.samples) })}>
          <textarea
            class="opt-json opt-share-text opt-share-samples"
            spellcheck={false}
            placeholder={t("rules.share.samplesPlaceholder")}
            value={samplesText}
            onInput={(e) => {
              samplesEdited.current = true;
              setSamplesText(e.currentTarget.value);
            }}
          />
          <span class="opt-field-hint">
            {t("rules.share.testsAttached", { count: String(attached.tests.length) })}
            {attached.skipped > 0 ? ` ${t("rules.share.testsSkipped", { count: String(attached.skipped) })}` : ""}
          </span>
        </Field>
      </div>
    </Modal>
  );
}
