/** 分享检查报告里的问题列表：按代码本地化，并指出受影响的本地规则 / 样例 / 测试。 */
import type { JSX } from "preact";
import type { SniffShareIssue } from "@/background/protocol";
import type { SniffRuleV1 } from "@/rules/schema";
import { useT } from "@/ui/i18n";
import { shareIssueText } from "../../lib/rule-share";

interface ShareIssueListProps {
  issues: readonly SniffShareIssue[];
  /** 本次分享的本地规则：`localRuleId` 显示成规则名。 */
  rules: readonly SniffRuleV1[];
}

export function ShareIssueList(props: ShareIssueListProps): JSX.Element {
  const t = useT();
  const ruleName = (localId: string): string => {
    const rule = props.rules.find((r) => r.id === localId);
    return rule ? rule.title || rule.id : localId;
  };
  return (
    <ul>
      {props.issues.map((issue, i) => (
        <li key={`${i}:${issue.code}`}>
          {issue.localRuleId ? <strong>{ruleName(issue.localRuleId)}</strong> : issue.ruleId ? <code>{issue.ruleId}</code> : null}{" "}
          {shareIssueText(t, issue)}
          {issue.sample ? (
            <div class="opt-reason-line">
              {t("rules.share.issue.sample")} <code>{issue.sample}</code>
            </div>
          ) : null}
          {issue.test ? (
            <div class="opt-reason-line">
              {t("rules.share.issue.test")} <code>{issue.test}</code>
            </div>
          ) : null}
        </li>
      ))}
    </ul>
  );
}
