import { describe, expect, test } from "bun:test";
import { isValidReferralCode, normalizeCode, parseReferralLink } from "../src/components/pricing/referralLink";

describe("parseReferralLink", () => {
  test("规范化推荐码并读取套餐", () => {
    expect(parseReferralLink("?ref=%20abcd1234%20&plan=lifetime")).toEqual({ code: "ABCD1234", plan: "lifetime" });
  });
  test("只有 ref 时 plan 为空", () => {
    expect(parseReferralLink("?ref=ABCD")).toEqual({ code: "ABCD", plan: null });
  });
  test("不合法的推荐码被忽略", () => {
    for (const ref of ["abc", "A".repeat(17), "AB-CD1", "ab cd12", "中文推荐码", ""]) {
      expect(parseReferralLink(`?ref=${encodeURIComponent(ref)}`).code).toBeNull();
    }
    expect(parseReferralLink("").code).toBeNull();
  });
  test("长度边界 4 / 16 合法", () => {
    expect(isValidReferralCode(normalizeCode("a1b2"))).toBe(true);
    expect(isValidReferralCode("A".repeat(16))).toBe(true);
  });
});
