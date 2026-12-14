import { readFileSync, readdirSync } from "node:fs";
import { createHash } from "node:crypto";

// 评审基线为无外部函数的 Aeneas 模板。只消除包名、换行和文件头行注释差异。
const emptyTemplate = "c174fdeff95a755160704b64a04d34b886538092c1ef0d57707762e1a6520f67";
function contents(path: string) {
  return readFileSync(path, "utf8").replaceAll("\r\n", "\n").replace(/^(?:--[^\n]*\n)*/, "");
}

export function auditExternals(dir: string, mod: string, pkg: string) {
  const root = `${dir}/${mod}`;
  const assumptions = readdirSync(`${root}/Assumptions`);
  const external = readdirSync(`${root}/Extraction`).filter(name => name.includes("External")).sort();
  if (assumptions.length !== 1 || assumptions[0] !== "FunsExternal.lean" ||
      external.join(",") !== "FunsExternal.lean,FunsExternal_Template.lean") {
    throw Error(`${mod}: 未登记的外部文件或缺失模板 ${JSON.stringify({ assumptions, external })}`);
  }
  const template = contents(`${root}/Extraction/FunsExternal_Template.lean`);
  const normalized = template.replace(`${mod}.Extraction.Types`, "Root.Extraction.Types")
    .replace(`open ${pkg}\n`, "open fluxdown_package\n");
  if (createHash("sha256").update(normalized).digest("hex") !== emptyTemplate) {
    throw Error(`${mod}: 外部模板已变化，核对 ${root}/Extraction/FunsExternal_Template.lean 和模型规格`);
  }
  const expected = template.replace("public import CoreModels\n", "public import CoreModels\npublic import Foundation.ScalarOrd\n");
  if (contents(`${root}/Assumptions/FunsExternal.lean`) !== expected ||
      contents(`${root}/Extraction/FunsExternal.lean`).trim() !== `module\n\npublic import ${mod}.Assumptions.FunsExternal`) {
    throw Error(`${mod}: 外部假设或导入与审核过的模板不符`);
  }
}
