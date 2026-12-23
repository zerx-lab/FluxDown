import { expect, test } from "bun:test";
import { prunableTags, sameAsset } from "./cnb_mirror";

test("prunes by version within each channel, not by list order or string order", () => {
  const tags = ["v0.6.9", "v0.6.11", "v0.6.10", "v0.7.0-rc.10", "v0.7.0-rc.9", "v0.7.0-rc.2"];
  expect(prunableTags(tags, "v0.6.11", { stable: 2, preview: 2 })).toEqual(["v0.6.9", "v0.7.0-rc.2"]);
});

test("never prunes the release being mirrored or tags it does not recognize", () => {
  const tags = ["v0.6.3", "v0.6.2", "v0.6.1", "nightly", "server-v0.4.8"];
  expect(prunableTags(tags, "v0.6.1", { stable: 1, preview: 1 })).toEqual(["v0.6.2"]);
});

test("an asset only counts as mirrored when size and sha256 both match", () => {
  const asset = { name: "a.zip", size: 3, digest: "sha256:aa" };
  expect(sameAsset(asset, { name: "a.zip", size: 3, hash_value: "aa" })).toBe(true);
  expect(sameAsset(asset, { name: "a.zip", size: 3, hash_value: "bb" })).toBe(false);
  expect(sameAsset(asset, { name: "a.zip", size: 4, hash_value: "aa" })).toBe(false);
  expect(sameAsset(asset, undefined)).toBe(false);
  // 任一端缺哈希都不能当作一致。
  expect(sameAsset({ ...asset, digest: null }, { name: "a.zip", size: 3 })).toBe(false);
});
