/**
 * SignPath 签名辅助（.github/actions/signpath-sign 调用）。
 *
 *   bun signpath.ts collect <dir> <flat>     把 dir 下全部 .exe 平铺到 flat（SignPath 配置只签 zip 根目录的 *.exe）
 *   bun signpath.ts complete <id> <out.zip>  核对请求来源 → 批准 → 等待完成 → 下载已签名 zip
 *   bun signpath.ts restore <signed> <dir>   把已签名文件按原路径覆盖回 dir
 *
 * 人工关卡是 GitHub 的 signpath-release 环境审批：批准后 job 才拿得到 SIGNPATH_APPROVER_TOKEN。
 * complete 只批准本次运行提交的请求（仓库、提交、运行 id、策略全部一致），来源缺失或不符一律拒绝。
 */
import { copyFile, mkdir } from "node:fs/promises";
import { join } from "node:path";

const POLL_MS = 10_000;
const TIMEOUT_MS = 60 * 60_000;
const MAX_TRANSIENT_FAILURES = 10;

export interface RequestInfo {
  signingPolicySlug?: string | null;
  origin?: {
    repositoryData?: { url?: string | null; commitId?: string | null } | null;
    buildData?: { url?: string | null } | null;
  } | null;
}

export interface Expected {
  policy: string;
  repoUrl: string;
  sha: string;
  runId: string;
}

const normalizeRepo = (url: string) => url.toLowerCase().replace(/\/$/, "").replace(/\.git$/, "");

/** 列出请求与本次运行不一致的字段；空数组 = 可以批准。 */
export function originMismatches(info: RequestInfo, want: Expected): string[] {
  const repo = info.origin?.repositoryData;
  const runId = /\/actions\/runs\/(\d+)(?:[/?#]|$)/.exec(info.origin?.buildData?.url ?? "")?.[1];
  const checks: [string, boolean][] = [
    ["signing policy", info.signingPolicySlug === want.policy],
    ["repository", normalizeRepo(repo?.url ?? "") === normalizeRepo(want.repoUrl)],
    ["commit", repo?.commitId?.toLowerCase() === want.sha.toLowerCase()],
    ["workflow run", runId === want.runId],
  ];
  return checks.filter(([, ok]) => !ok).map(([name]) => name);
}

class TransientError extends Error {}

async function call(url: string, token: string, method = "GET"): Promise<Response> {
  let status: number;
  let body: ArrayBuffer;
  try {
    const res = await fetch(url, {
      method,
      headers: { Authorization: `Bearer ${token}` },
      signal: AbortSignal.timeout(300_000),
    });
    status = res.status;
    // 在这里读完：正文中途断线同样要重试，否则已批准的签名得重新审批。
    body = await res.arrayBuffer();
  } catch (e) {
    throw new TransientError(`${method} ${url}: ${e}`);
  }
  if (status >= 200 && status < 300) return new Response(body);
  const message = `${method} ${url}: HTTP ${status} ${new TextDecoder().decode(body).slice(0, 500)}`;
  throw status === 429 || status >= 500 ? new TransientError(message) : new Error(message);
}

export interface CompleteOptions {
  /** …/Api/v1/<organization>/SigningRequests/<id> */
  requestUrl: string;
  submitterToken: string;
  approverToken: string;
  expected: Expected;
  output: string;
  pollMs?: number;
  timeoutMs?: number;
}

/** 批准并等待一个签名请求，成功后把已签名 zip 写到 output。 */
export async function complete(o: CompleteOptions): Promise<void> {
  const deadline = Date.now() + (o.timeoutMs ?? TIMEOUT_MS);
  let failures = 0;
  let approved = false;
  while (true) {
    try {
      const state = (await (await call(`${o.requestUrl}/Status`, o.submitterToken)).json()) as {
        status: string;
        isFinalStatus: boolean;
      };
      if (state.isFinalStatus) {
        if (state.status !== "Completed") throw new Error(`Signing request ended as ${state.status}`);
        await Bun.write(o.output, await call(`${o.requestUrl}/SignedArtifact`, o.submitterToken));
        return;
      }
      if (state.status === "WaitingForApproval" && !approved) {
        const info = (await (await call(o.requestUrl, o.submitterToken)).json()) as RequestInfo;
        const mismatches = originMismatches(info, o.expected);
        if (mismatches.length > 0) {
          throw new Error(`Refusing to approve: ${mismatches.join(", ")} does not match this workflow run`);
        }
        await call(`${o.requestUrl}/Approve`, o.approverToken, "POST");
        approved = true;
        console.log("Signing request approved");
      }
      failures = 0;
    } catch (e) {
      if (!(e instanceof TransientError) || ++failures > MAX_TRANSIENT_FAILURES) throw e;
      console.warn(`::warning::${e.message}`);
    }
    if (Date.now() >= deadline) throw new Error("Timed out waiting for the signing request");
    await Bun.sleep(o.pollMs ?? POLL_MS);
  }
}

const flatName = (path: string) => path.replaceAll(/[\\/]/g, "__");

async function executables(dir: string): Promise<string[]> {
  const files = await Array.fromAsync(new Bun.Glob("**/*.exe").scan({ cwd: dir }));
  if (files.length === 0) throw new Error(`No .exe files in ${dir}`);
  return files.sort();
}

export async function collect(dir: string, flat: string): Promise<void> {
  await mkdir(flat, { recursive: true });
  for (const file of await executables(dir)) {
    console.log(file);
    await copyFile(join(dir, file), join(flat, flatName(file)));
  }
}

export async function restore(signed: string, dir: string): Promise<void> {
  const files = await executables(dir);
  const got = new Set(await executables(signed));
  const missing = files.filter((file) => !got.has(flatName(file)));
  if (missing.length > 0 || got.size !== files.length) {
    throw new Error(`Signed files do not match the submitted ones (missing: ${missing.join(", ") || "none"})`);
  }
  for (const file of files) await copyFile(join(signed, flatName(file)), join(dir, file));
}

function env(name: string): string {
  const value = process.env[name];
  if (!value) throw new Error(`Missing environment variable ${name}`);
  return value;
}

if (import.meta.main) {
  const [command, a, b] = process.argv.slice(2);
  if (!a || !b) throw new Error("Usage: signpath.ts collect|complete|restore <a> <b>");
  if (command === "collect") await collect(a, b);
  else if (command === "restore") await restore(a, b);
  else if (command === "complete") {
    await complete({
      requestUrl: `https://app.signpath.io/Api/v1/${env("SIGNPATH_ORGANIZATION_ID")}/SigningRequests/${a}`,
      submitterToken: env("SIGNPATH_API_TOKEN"),
      approverToken: env("SIGNPATH_APPROVER_TOKEN"),
      expected: {
        policy: env("SIGNPATH_POLICY"),
        repoUrl: `${env("GITHUB_SERVER_URL")}/${env("GITHUB_REPOSITORY")}`,
        sha: env("GITHUB_SHA"),
        runId: env("GITHUB_RUN_ID"),
      },
      output: b,
    });
  } else throw new Error(`Unknown command ${command}`);
}
