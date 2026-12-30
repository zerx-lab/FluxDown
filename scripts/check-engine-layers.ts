// 引擎分层棘轮：`native/engine/src` 的顶层模块只能依赖同层或更低层。
// 存量违规登记在 engine-layers-baseline.json，只减不增。
//
//   bun scripts/check-engine-layers.ts            校验，不一致退出 1
//   bun scripts/check-engine-layers.ts --update   切断依赖后收缩基线
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, normalize } from "node:path";

/** 从低到高；新增顶层模块必须在这里登记。 */
export const LAYERS: readonly (readonly [name: string, modules: string])[] = [
  ["types", `bt_durability bt_file_rule config_defaults credential_scope data_dir diagnostic_windows disk_space error events exclusive_rename
    ffmpeg_args file_exists file_hash logger mark_of_the_web mem_budget model naming net_failure path_guard
    path_scheduler peer_source proc raster recording_state remux_scratch route segment_advisor selection site_auth site_request_headers
    site_user_agent speed_limiter speed_meter subscription_folder task_jobs temp_file_guard thunder tls transfer_activity
    ts_remux url_kind user_dirs write_leases`],
  ["storage", "auth conn_policy db publication queue_order speed_history task_activity"],
  ["net", `auto_proxy bt_config bt_types cdn client_cache components egress egress_router geoip http_client
    http_request http_resume multi_nic net_iface pac pac_js protocol_proxy proxy_config request_spec
    route_health tracker_subscription`],
  ["job", `category_route intercept intercept_port job landed_output media_output media_plan output pac_route
    recording rule_route subscription`],
  ["protocol", `auto_probe bt_downloader bt_guard bt_local_seed bt_move bt_partfile bt_seeding bt_sparse
    bt_status bt_task_files bt_verify bt_window dash_downloader downloader drop_input ed2k flv_downloader ftp_downloader
    hls_downloader http_exchange meta_prober segment_coordinator subscription_local`],
  ["extension", "plugin rss webhook"],
  ["scheduling", "download_manager task_edit"],
  ["facade", "event_loop lib"],
];

export interface Violations {
  /** `低层模块 -> 高层模块`。 */
  upward: string[];
  /** 同层内的强连通分量。 */
  cycles: string[][];
}

export interface Graph {
  modules: Set<string>;
  edges: Map<string, Set<string>>;
}

type ReadSource = (path: string) => string | undefined;

/** 把注释、字符串和字符字面量替换成等长空白，后续按括号匹配时不受其内容干扰。 */
function blank(source: string): string {
  const token =
    /\/\/[^\n]*|\/\*|\b(?:b|c)?r(#*)"|"(?:[^"\\]|\\[\s\S])*"|'(?:[^'\\\n]|\\(?:u\{[^}]*\}|x[\da-fA-F]{2}|.))'/gu;
  const spaces = (text: string) => text.replace(/[^\n]/g, " ");
  let out = "";
  let from = 0;
  for (let match = token.exec(source); match; match = token.exec(source)) {
    let end = token.lastIndex;
    if (match[0] === "/*") {
      const delimiter = /\/\*|\*\//g;
      delimiter.lastIndex = end;
      let depth = 1;
      while (depth > 0) {
        const next = delimiter.exec(source);
        if (!next) break;
        depth += next[0] === "/*" ? 1 : -1;
        end = delimiter.lastIndex;
      }
    } else if (match[1] !== undefined) {
      const close = source.indexOf(`"${match[1]}`, end);
      end = close < 0 ? source.length : close + 1 + match[1].length;
    }
    out += source.slice(from, match.index) + spaces(source.slice(match.index, end));
    from = token.lastIndex = end;
  }
  return out + source.slice(from);
}

const CLOSING: Record<string, string> = { "{": "}", "(": ")", "[": "]" };

function closingIndex(text: string, open: number): number {
  const opening = text[open] ?? "";
  const closing = CLOSING[opening];
  let depth = 0;
  for (let i = open; i < text.length; i++) {
    if (text[i] === opening) depth++;
    else if (text[i] === closing && --depth === 0) return i;
  }
  return text.length;
}

/** 属性所修饰的条目 / 语句 / 字段的结尾。 */
function itemEnd(text: string, start: number): number {
  let at = start;
  for (;;) {
    while (/\s/.test(text[at] ?? "")) at++;
    if (text[at] !== "#") break;
    at = closingIndex(text, text.indexOf("[", at)) + 1;
  }
  for (; at < text.length; at++) {
    const char = text[at] ?? "";
    if (char === ";" || char === ",") return at + 1;
    if (char === "{") return closingIndex(text, at) + 1;
    if (char === "(" || char === "[") at = closingIndex(text, at);
    else if (char === "}" || char === ")") return at;
  }
  return at;
}

/** 条件里 `any(..)` / `not(..)` 中的 `test` 不代表只在测试里编译。 */
function dropAlternatives(condition: string): string {
  let out = condition;
  for (;;) {
    const at = out.search(/\b(?:any|not)\s*\(/);
    if (at < 0) return out;
    out = out.slice(0, at) + out.slice(closingIndex(out, out.indexOf("(", at)) + 1);
  }
}

/** 去掉只在测试里编译的条目：`cfg(test)`、`cfg(all(.., test, ..))`。 */
function dropTests(text: string): string {
  const attribute = /#!?\[\s*cfg\s*\(\s*(?:test\s*\)|all\s*\()/g;
  let out = text;
  for (let match = attribute.exec(text); match; match = attribute.exec(text)) {
    const close = closingIndex(text, text.indexOf("[", match.index));
    if (!/\btest\b/.test(dropAlternatives(text.slice(match.index, close)))) continue;
    const end = match[0].startsWith("#!") ? text.length : itemEnd(text, close + 1);
    out = out.slice(0, match.index) + text.slice(match.index, end).replace(/[^\n]/g, " ") + out.slice(end);
    attribute.lastIndex = end;
  }
  return out;
}

function splitGroup(body: string): string[] {
  const parts: string[] = [];
  let depth = 0;
  let from = 0;
  for (let i = 0; i < body.length; i++) {
    if (body[i] === "{") depth++;
    else if (body[i] === "}") depth--;
    else if (body[i] === "," && depth === 0) {
      parts.push(body.slice(from, i));
      from = i + 1;
    }
  }
  return [...parts, body.slice(from)].map((part) => part.trim()).filter(Boolean);
}

/** `at` 处路径到达 crate 根之后的首段；`up` 是还要向上走的层数，分组展开成多段。 */
function firstSegments(text: string, at: number, up: number): string[] {
  if (text[at] === "{") {
    return splitGroup(text.slice(at + 1, closingIndex(text, at))).flatMap((part) => firstSegments(part, 0, up));
  }
  const parent = /^super\s*::\s*/.exec(text.slice(at, at + 128))?.[0];
  if (parent) return firstSegments(text, at + parent.length, up - 1);
  if (up > 0) return [];
  const name = /^(?:r#)?(\w+|\*)/.exec(text.slice(at, at + 128))?.[1];
  return name ? [name] : [];
}

/** `use` 树的叶子：可见名 → 首段。 */
function useLeaves(tree: string, first?: string): [name: string, first: string][] {
  const brace = tree.indexOf("{");
  const prefix = (brace < 0 ? tree : tree.slice(0, brace)).replace(/^(?:crate|self)\s*::/, "");
  const head = first ?? /\w+/.exec(prefix)?.[0];
  if (brace >= 0) {
    return splitGroup(tree.slice(brace + 1, closingIndex(tree, brace))).flatMap((part) => useLeaves(part, head));
  }
  const name = /(\w+)\s*$/.exec(tree)?.[1];
  return name && head ? [[name, head]] : [];
}

interface Module {
  path: string[];
  text: string;
}

/** 从 `lib.rs` 沿 `mod` 声明收集全部非测试模块源码。 */
function collectModules(root: string, read: ReadSource): Module[] {
  const modules: Module[] = [];
  const visit = (file: string, path: string[], childDir: string) => {
    const raw = read(file);
    if (raw === undefined) throw Error(`找不到模块文件 ${file}`);
    const text = dropTests(blank(raw));
    const scan = (from: number, to: number, path: string[], dir: string, inline: boolean) => {
      // 内联模块单独成段，`super::` 才能按正确的深度解析。
      let own = "";
      let last = from;
      const declaration = /\bmod\s+(\w+)\s*([;{])/g;
      declaration.lastIndex = from;
      for (let match = declaration.exec(text); match && match.index < to; match = declaration.exec(text)) {
        const [, name = "", kind] = match;
        const open = declaration.lastIndex - 1;
        if (kind === "{") {
          const close = closingIndex(text, open);
          own += text.slice(last, match.index);
          last = declaration.lastIndex = close + 1;
          scan(open + 1, close, [...path, name], join(dir, name), true);
          continue;
        }
        const before = raw.slice(text.lastIndexOf(";", match.index) + 1, match.index);
        const custom = /#\[path\s*=\s*"([^"]+)"\]\s*(?:#\[[^\n]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?$/.exec(before)?.[1];
        if (custom) {
          const child = normalize(join(inline ? dir : dirname(file), custom));
          visit(child, [...path, name], dirname(child));
          continue;
        }
        const flat = join(dir, `${name}.rs`);
        visit(read(flat) === undefined ? join(dir, name, "mod.rs") : flat, [...path, name], join(dir, name));
      }
      modules.push({ path, text: own + text.slice(last, to) });
    };
    scan(0, text.length, path, childDir, false);
  };
  visit(join(root, "lib.rs"), [], root);
  return modules;
}

export function buildGraph(root: string, read: ReadSource): Graph {
  const sources = collectModules(root, read);
  const modules = new Set(sources.map(({ path }) => path[0] ?? "lib"));
  // `crate::名字` 不是顶层模块时，可能是导出宏或 lib.rs 的重导出；按定义处计依赖。
  const aliases = new Map<string, string>();
  for (const { path, text } of sources) {
    for (const [, name = ""] of text.matchAll(/#\[macro_export\]\s*macro_rules!\s*(\w+)/g)) {
      aliases.set(name, path[0] ?? "lib");
    }
    if (path.length > 0) continue;
    for (const [, tree = ""] of text.matchAll(/\buse\s+([^;]+);/g)) {
      for (const [name, first] of useLeaves(tree)) if (modules.has(first)) aliases.set(name, first);
    }
  }

  const edges = new Map([...modules].map((name) => [name, new Set<string>()] as const));
  for (const { path, text } of sources) {
    const from = path[0];
    if (from === undefined) continue;
    const reference = /(?<![\w:])(?:self\s*::\s*)?(?:\$?crate|super(?:\s*::\s*super)*)\s*::\s*/g;
    for (const match of text.matchAll(reference)) {
      const ups = match[0].match(/super/g)?.length;
      const up = ups === undefined ? 0 : path.length - ups;
      for (const segment of firstSegments(text, match.index + match[0].length, up)) {
        const target = modules.has(segment) ? segment : (aliases.get(segment) ?? "lib");
        if (target !== from) edges.get(from)?.add(target);
      }
    }
  }
  return { modules, edges };
}

function cyclesOf(edges: Map<string, Set<string>>): string[][] {
  const index = new Map<string, number>();
  const low = new Map<string, number>();
  const stack: string[] = [];
  const cycles: string[][] = [];
  const visit = (node: string): number => {
    const order = index.size;
    index.set(node, order);
    stack.push(node);
    let lowest = order;
    for (const next of edges.get(node) ?? []) {
      if (!index.has(next)) lowest = Math.min(lowest, visit(next));
      else if (stack.includes(next)) lowest = Math.min(lowest, low.get(next) ?? index.get(next) ?? order);
    }
    low.set(node, lowest);
    if (lowest === order) {
      const component = stack.splice(stack.indexOf(node));
      if (component.length > 1) cycles.push(component.sort());
    }
    return lowest;
  };
  for (const node of edges.keys()) if (!index.has(node)) visit(node);
  return cycles.sort((a, b) => a.join().localeCompare(b.join()));
}

export function findViolations(graph: Graph, layers = LAYERS): Violations {
  const rank = new Map(layers.flatMap(([, names], i) => names.split(/\s+/).map((name) => [name, i] as const)));
  const unregistered = [...graph.modules].filter((name) => !rank.has(name));
  if (unregistered.length > 0) throw Error(`顶层模块没有登记层级（LAYERS）：${unregistered.join("、")}`);
  const removed = [...rank.keys()].filter((name) => !graph.modules.has(name));
  if (removed.length > 0) throw Error(`LAYERS 登记了不存在的模块：${removed.join("、")}`);

  const upward: string[] = [];
  const sameLayer = new Map<string, Set<string>>();
  for (const [from, targets] of graph.edges) {
    const own = rank.get(from) ?? 0;
    sameLayer.set(from, new Set([...targets].filter((to) => rank.get(to) === own)));
    for (const to of targets) if ((rank.get(to) ?? 0) > own) upward.push(`${from} -> ${to}`);
  }
  return { upward: upward.sort(), cycles: cyclesOf(sameLayer) };
}

/** 与基线的差异；空数组表示一致。 */
export function compare(actual: Violations, baseline: Violations): string[] {
  const label = (cycle: string[]) => cycle.join(" + ");
  const diff = (now: string[], known: string[], kind: string) => [
    ...now.filter((item) => !known.includes(item)).map((item) => `新增${kind}：${item}`),
    ...known.filter((item) => !now.includes(item)).map((item) => `基线中的${kind}已消失，请收缩基线：${item}`),
  ];
  return [
    ...diff(actual.upward, baseline.upward, "向上依赖"),
    ...diff(actual.cycles.map(label), baseline.cycles.map(label), "同层环"),
  ];
}

if (import.meta.main) {
  const repo = join(import.meta.dir, "..");
  const baselinePath = join(import.meta.dir, "engine-layers-baseline.json");
  const read: ReadSource = (path) => (existsSync(path) ? readFileSync(path, "utf8") : undefined);
  const graph = buildGraph(join(repo, "native/engine/src"), read);
  const actual = findViolations(graph);
  if (process.argv.includes("--update")) {
    writeFileSync(baselinePath, `${JSON.stringify(actual, null, 2)}\n`);
  }
  const problems = compare(actual, JSON.parse(readFileSync(baselinePath, "utf8")) as Violations);
  if (problems.length > 0) {
    console.error(problems.join("\n"));
    console.error("新增依赖：把公共类型下移，或让上层注入。切断存量后：bun scripts/check-engine-layers.ts --update");
    process.exit(1);
  }
  const whole = cyclesOf(graph.edges).reduce((largest, cycle) => Math.max(largest, cycle.length), 0);
  console.log(
    `engine layers ok：${graph.modules.size} 个模块，存量向上依赖 ${actual.upward.length} 对，同层环 ${actual.cycles.length} 个，最大环 ${whole} 个模块`,
  );
}
