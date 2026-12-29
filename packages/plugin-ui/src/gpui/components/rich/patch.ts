// unified / Git diff 的校验与摘要；报错文字与 gpui-component 的 `DiffFile::parse` 一致。
export interface Hunk {
  /** 完整的 `@@ … @@` 行。 */
  header: string;
  /** 本段之前 patch 没有给出的行数。 */
  hidden: number;
}

export interface FileSummary {
  path: string;
  oldPath: string | null;
  added: number;
  deleted: number;
  status: "modified" | "added" | "deleted" | "renamed" | "copied";
}

export interface Patch {
  files: number;
  /** 只有一个文件时它的摘要（原生视图不给单文件画文件头）。 */
  single: FileSummary | null;
  hunks: Hunk[];
}

function fail(line: number, message: string): never {
  throw new TypeError(`patch line ${line}: ${message}`);
}

function range(value: string | undefined, sign: string, line: number): [number, number] {
  const match = value?.startsWith(sign) ? /^(\d+)(?:,(\d+))?$/.exec(value.slice(1)) : null;
  const start = Number(match?.[1]);
  const count = Number(match?.[2] ?? 1);
  if (!match || (count > 0 && start === 0)) fail(line, "invalid hunk header");
  return [start, count];
}

export function parsePatch(patch: string): Patch {
  const lines = patch.split("\n");
  if (lines[lines.length - 1] === "") lines.pop();
  if (lines.find((line) => line.startsWith("diff --git ") || line.startsWith("--- "))?.endsWith("\r"))
    for (let i = 0; i < lines.length; i++) lines[i] = lines[i]!.replace(/\r$/, "");

  const hunks: Hunk[] = [];
  const summary: FileSummary = { path: "", oldPath: null, added: 0, deleted: 0, status: "modified" };
  const name = (value: string) => {
    const path = value.split("\t")[0]!;
    return path === "/dev/null" ? null : path.replace(/^[ab]\//, "");
  };
  let files = 0;
  let open = false;
  let headers = false;
  let binary = false;
  let previousEnd = 0;
  const begin = () => {
    files++;
    open = true;
    headers = binary = false;
    previousEnd = 0;
  };

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]!;
    if (line.startsWith("diff --cc ") || line.startsWith("diff --combined ") || line.startsWith("@@@"))
      fail(i + 1, "combined diffs are not supported");
    if (line.startsWith("diff --git ")) {
      begin();
      summary.path = line.split(" b/")[1] ?? "";
    } else if (line === "-- " || line === "--") {
      open = headers = false;
    } else if (line.startsWith("--- ")) {
      if (!open || headers) begin();
      const next = lines[++i];
      if (!next?.startsWith("+++ ")) fail(i + 1, "expected modified file header");
      const before = name(line.slice(4));
      const after = name(next.slice(4));
      if (before === null && after === null) fail(i + 1, "both file sides are missing");
      summary.oldPath = before;
      summary.path = after ?? before!;
      if (before === null) summary.status = "added";
      else if (after === null) summary.status = "deleted";
      headers = true;
    } else if (line.startsWith("@@ ")) {
      if (!open) fail(i + 1, "hunk has no file header");
      if (!headers) fail(i + 1, "hunk requires original and modified file headers");
      const end = line.indexOf(" @@", 3);
      const fields = end < 0 ? [] : line.slice(3, end).split(/\s+/);
      if (fields.length !== 2) fail(i + 1, "invalid hunk header");
      const [oldStart, oldCount] = range(fields[0], "-", i + 1);
      const newCount = range(fields[1], "+", i + 1)[1];
      const first = oldStart + (oldCount === 0 ? 1 : 0);
      if (first <= previousEnd) fail(i + 1, "overlapping or unordered hunks");
      hunks.push({ header: line, hidden: first - previousEnd - 1 });
      previousEnd = first + oldCount - 1;
      const after = body(lines, i + 1, oldCount, newCount);
      while (++i < after) {
        if (lines[i]!.startsWith("+")) summary.added++;
        else if (lines[i]!.startsWith("-")) summary.deleted++;
      }
      i--;
    } else if (!binary) {
      if (line.startsWith("new file mode ")) summary.status = "added";
      else if (line.startsWith("deleted file mode ")) summary.status = "deleted";
      else if (line.startsWith("rename from ")) summary.status = "renamed";
      else if (line.startsWith("copy from ")) summary.status = "copied";
      if (headers && /^([+ -]|\\ No newline)/.test(line)) fail(i + 1, "source line outside a hunk");
      if (open && (line.startsWith("Binary files ") || line === "GIT binary patch")) binary = true;
    }
  }
  if (files === 0 && patch.trim()) fail(1, "expected a unified or Git diff");
  return { files, single: files === 1 ? summary : null, hunks };
}

/** 按声明的行数走完一段，返回下一行下标。 */
function body(lines: string[], i: number, oldCount: number, newCount: number): number {
  let oldUsed = 0;
  let newUsed = 0;
  let last = "";
  for (; i < lines.length; i++) {
    const content = lines[i]!;
    if (content === "\\ No newline at end of file") {
      if (!last) fail(i + 1, "newline marker has no preceding source line");
      last = "";
      continue;
    }
    if (oldUsed === oldCount && newUsed === newCount) break;
    const tag = content[0] ?? " ";
    if (tag !== " " && tag !== "+" && tag !== "-") fail(i + 1, "hunk ended before its declared line counts");
    if (tag !== "+" && oldUsed >= oldCount) fail(i + 1, "hunk exceeds original line count");
    if (tag !== "-" && newUsed >= newCount) fail(i + 1, "hunk exceeds modified line count");
    if (tag !== "+") oldUsed++;
    if (tag !== "-") newUsed++;
    last = tag;
  }
  if (oldUsed !== oldCount || newUsed !== newCount) fail(i + 1, "hunk ended before its declared line counts");
  return i;
}
