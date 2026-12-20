import { beforeEach, expect, test } from "bun:test";
import { bustApiCaches, cacheGeneration, getCached, setCached } from "../src/lib/api-cache";

beforeEach(() => {
  bustApiCaches();
});

test("回源期间收到发版失效时丢弃旧数据，下一次回源可写入", () => {
  const before = cacheGeneration();
  bustApiCaches(); // webhook 在回源途中到达
  setCached("release:frontier", { tag: "v0.6.14" }, before);
  expect(getCached("release:frontier", Infinity)).toBeNull();

  setCached("release:frontier", { tag: "v0.6.15-rc.1" }, cacheGeneration());
  expect(getCached<{ tag: string }>("release:frontier", Infinity)?.tag).toBe("v0.6.15-rc.1");
});
