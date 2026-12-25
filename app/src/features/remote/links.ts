// 下发面板里的文字 → 能下发的链接，以及认不出的行。
import { entryToText, joinContinuations, parseEntries, rustTrim, type UrlEntry } from "../../shared/links";
import { linkScheme } from "../../shell";

export interface DispatchLinks {
  entries: readonly UrlEntry[];
  /** 不能下发的行，原样保留。 */
  rejected: readonly string[];
}

/** 此版本认得的链接；BT、eD2K 由各自的模块登记。 */
const supported = ({ url }: UrlEntry): boolean => /^(?:https?|ftps?):/i.test(url) || linkScheme(url) !== undefined;

export function readLinks(text: string): DispatchLinks {
  const parsed = parseEntries(text, false);
  return {
    entries: parsed.filter(supported),
    rejected: [...parsed.filter((entry) => !supported(entry)).map(entryToText), ...strayLines(text)],
  };
}

/** 没有链接、也不属于上一条链接的行。 */
function strayLines(text: string): string[] {
  let continues = false;
  return joinContinuations(text)
    .split("\n")
    .filter((raw) => {
      const line = rustTrim(raw);
      if (line === "" || line.startsWith("#")) return false;
      if (parseEntries(raw, false).length > 0) {
        continues = true;
        return false;
      }
      if (continues && /^[ \t]/.test(raw)) return false;
      continues = false;
      return true;
    });
}
