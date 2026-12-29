// 证据里的事实，一行一项；没有内容的字段不写。
import { fmt, translate } from "../../../i18n";
import type { JsonValue } from "../../../shared/protocol";
import { EVIDENCE_FACT_KEYS, evidenceFacts } from "../../../shared/settings";

export const factLines = (evidence: JsonValue | undefined): string[] =>
  evidenceFacts(evidence, fmt.bytes).map((fact) => `${translate(EVIDENCE_FACT_KEYS[fact.id])} ${fact.value}`);
