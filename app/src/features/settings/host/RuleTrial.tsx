// 编辑站点代理规则时，用一个网址试这份草稿；是否命中由主机的引擎判断。
import type { JSX } from "nsh";
import { signal, untracked } from "nsh";
import { t } from "../../../i18n";
import type { ProxyRuleIssue } from "../../../shared/protocol";
import { encodeProxyRules, type ProxyRule } from "../../../shared/settings";
import { reasonOf, usePageHost } from "../../../shell";
import { Field, IconButton } from "../../../ui";

/** 用一个网址试草稿，不看其他规则。 */
export function RuleTrial(props: {
  rule: ProxyRule;
  read: () => ProxyRule;
  onIssues: (issues: readonly ProxyRuleIssue[]) => void;
}): JSX.Element {
  const host = usePageHost();
  const { rpc } = host;
  const url = signal("");
  const busy = signal(false);
  const error = signal<string | null>(null);
  /** 结果只对试的那份草稿与网址有效。 */
  const outcome = signal<{ hit: boolean; url: string; pattern: string; match: string } | null>(null);
  const shown = () => {
    const last = outcome();
    if (last === null || last.url !== url() || last.pattern !== props.rule.pattern || last.match !== props.rule.match) return undefined;
    return t(last.hit ? "proxyRuleTryHit" : "proxyRuleTryMiss");
  };
  const run = async () => {
    const typed = untracked(url);
    const { pattern, match } = untracked(() => props.rule);
    if (typed.trim() === "" || untracked(busy)) return;
    busy.set(true);
    error.set(null);
    try {
      const response = await rpc.daemon.config.proxyRoute({
        url: typed.trim(),
        rules: encodeProxyRules([{ ...props.read(), enabled: true }]),
      });
      props.onIssues(response.issues);
      if (response.issues.length > 0) return;
      if (response.reason === "invalidUrl") error.set(t("proxyRouteInvalidUrl"));
      else outcome.set({ hit: Boolean(response.matched), url: typed, pattern, match });
    } catch (reason) {
      error.set(reasonOf(reason, host.name()));
    } finally {
      busy.set(false);
    }
  };
  return (
    <Field
      label={t("proxyRuleTry")}
      kind="url"
      placeholder={t("proxyRouteUrlPlaceholder")}
      hint={shown()}
      error={error()}
      value={url()}
      onChange={(value) => {
        error.set(null);
        url.set(value);
      }}
      returnKey="go"
      onSubmit={() => void run()}
      trailing={
        <IconButton
          icon="play"
          label={t("proxyRouteCheck")}
          busy={busy()}
          disabled={url().trim() === "" || host.data.readonly()}
          onPress={() => void run()}
          testID="rule-try"
        />
      }
      testID="rule-try-url"
    />
  );
}
