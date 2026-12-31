// 同意记录与插件脚本的存储（`fluxdown.storage`），只在这部手机上。规则与扩展同一份实现，一个键一个文件。
import { exists, readFile, rename, unlink, writeFile } from "fs/promises";
import process from "process";
import { sha256Hex } from "../../../shared/files";
import { createPageScriptStore } from "../../../shared/pageScripts";

/** 键里带插件标识，取哈希当文件名，免得它拼出目录外的路径。 */
const fileOf = (key: string): string => `${process.dataDir}/browser/scripts-${sha256Hex(key)}.json`;

export const scriptStore = createPageScriptStore({
  async get(keys) {
    const found: Record<string, unknown> = {};
    for (const key of [keys].flat()) {
      const path = fileOf(key);
      if (!(await exists(path))) continue;
      const text = await readFile(path, "utf8");
      try {
        found[key] = JSON.parse(text);
      } catch {
        // 坏掉的当作没有：同意记录丢了要重新同意，不会多放行。
      }
    }
    return found;
  },
  async set(values) {
    for (const [key, value] of Object.entries(values)) {
      const path = fileOf(key);
      await writeFile(`${path}.new`, JSON.stringify(value));
      await rename(`${path}.new`, path);
    }
  },
  async remove(keys) {
    for (const key of [keys].flat()) {
      const path = fileOf(key);
      if (await exists(path)) await unlink(path);
    }
  },
});
