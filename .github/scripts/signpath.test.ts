import { afterEach, expect, test } from "bun:test";
import { mkdtemp, mkdir, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { collect, complete, originMismatches, restore, type RequestInfo } from "./signpath";

const expected = {
  policy: "release-signing",
  repoUrl: "https://github.com/zerx-lab/FluxDown",
  sha: "abc123",
  runId: "42",
};
const own: RequestInfo = {
  signingPolicySlug: "release-signing",
  origin: {
    repositoryData: { url: "https://github.com/zerx-lab/FluxDown.git", commitId: "abc123" },
    buildData: { url: "https://github.com/zerx-lab/FluxDown/actions/runs/42/attempts/1" },
  },
};

const cleanups: (() => unknown)[] = [];
afterEach(async () => {
  for (const cleanup of cleanups.splice(0)) await cleanup();
});

async function tempDir() {
  const dir = await mkdtemp(join(tmpdir(), "signpath-"));
  cleanups.push(() => rm(dir, { recursive: true }));
  return dir;
}

/** 依次返回 statuses（最后一个重复）；数字 = 该次查询返回此 HTTP 状态码。 */
async function run(statuses: (string | number)[], info: RequestInfo = own, timeoutMs = 5_000, brokenDownloads = 0) {
  const approvals: (string | null)[] = [];
  const server = Bun.serve({
    port: 0,
    fetch(req) {
      const path = new URL(req.url).pathname;
      if (path === "/r/Status") {
        const status = statuses.length > 1 ? statuses.shift()! : statuses[0]!;
        if (typeof status === "number") return new Response("", { status });
        return Response.json({ status, isFinalStatus: ["Completed", "Denied"].includes(status) });
      }
      if (path === "/r/Approve" && req.method === "POST") {
        approvals.push(req.headers.get("authorization"));
        return new Response(null, { status: 204 });
      }
      if (path === "/r/SignedArtifact") {
        if (brokenDownloads-- > 0) {
          let sent = false;
          return new Response(
            new ReadableStream({
              pull(controller) {
                if (sent) controller.error(new Error("connection lost"));
                else controller.enqueue(new TextEncoder().encode("sig"));
                sent = true;
              },
            }),
          );
        }
        return new Response("signed");
      }
      return Response.json(info);
    },
  });
  cleanups.push(() => server.stop(true));
  const output = join(await tempDir(), "signed.zip");
  const result = complete({
    requestUrl: `http://localhost:${server.port}/r`,
    submitterToken: "submitter",
    approverToken: "approver",
    expected,
    output,
    pollMs: 1,
    timeoutMs,
  });
  return { result, approvals, output };
}

test("approves its own request once with the approver token and downloads the result", async () => {
  const { result, approvals, output } = await run([
    "InProgress", 503, "WaitingForApproval", "WaitingForApproval", "InProgress", "Completed",
  ]);
  await result;
  expect(approvals).toEqual(["Bearer approver"]);
  expect(await Bun.file(output).text()).toBe("signed");
});

test("a signed artifact cut off mid-download is fetched again", async () => {
  const { result, output } = await run(["Completed"], own, 5_000, 1);
  await result;
  expect(await Bun.file(output).text()).toBe("signed");
});

test("never approves a request from another run", async () => {
  const foreign = structuredClone(own);
  foreign.origin!.buildData!.url = "https://github.com/zerx-lab/FluxDown/actions/runs/421";
  const { result, approvals } = await run(["WaitingForApproval"], foreign);
  expect(result).rejects.toThrow("workflow run");
  await result.catch(() => {});
  expect(approvals).toEqual([]);
});

test("a denied, unauthorized or stuck request fails", async () => {
  expect((await run(["Denied"])).result).rejects.toThrow("Denied");
  expect((await run([401])).result).rejects.toThrow("HTTP 401");
  expect((await run(["InProgress"], own, 20)).result).rejects.toThrow("Timed out");
});

test("missing or different origin data is a mismatch", () => {
  expect(originMismatches(own, expected)).toEqual([]);
  expect(originMismatches({}, expected)).toHaveLength(4);
  expect(originMismatches({ ...own, signingPolicySlug: "test-signing" }, expected)).toEqual(["signing policy"]);
  expect(originMismatches(own, { ...expected, sha: "def" })).toEqual(["commit"]);
  expect(originMismatches(own, { ...expected, repoUrl: "https://github.com/fork/FluxDown" })).toEqual(["repository"]);
});

test("same-named executables from different directories survive the round trip", async () => {
  const root = await tempDir();
  const [src, flat] = [join(root, "src"), join(root, "flat")];
  for (const arch of ["x64", "arm64"]) {
    await mkdir(join(src, arch), { recursive: true });
    await Bun.write(join(src, arch, "a.exe"), arch);
    await Bun.write(join(src, arch, "crt.dll"), "dll");
  }
  await collect(src, flat);
  for (const arch of ["x64", "arm64"]) await Bun.write(join(flat, `${arch}__a.exe`), `${arch} signed`);
  await restore(flat, src);
  expect(await Bun.file(join(src, "x64/a.exe")).text()).toBe("x64 signed");
  expect(await Bun.file(join(src, "arm64/a.exe")).text()).toBe("arm64 signed");

  await rm(join(flat, "arm64__a.exe"));
  expect(restore(flat, src)).rejects.toThrow("arm64");
});
