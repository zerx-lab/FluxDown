import { describe, expect, test } from "bun:test";
import { isValidReferralCode, normalizeCode, parseReferralLink } from "../src/components/pricing/referralLink";
import { rejectedReferralMessage } from "../src/components/pricing/rejectedReferralMessage";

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

test("本人推广链接与手填推荐码使用相同的归属判定", () => {
  const ownCodes = [{ code: "OTHER123" }, { code: "BUYR1234" }];
  const link = parseReferralLink("?ref=%20buyr1234%20");
  expect(rejectedReferralMessage(link.code!, ownCodes)).toBe("referralSelfUse");
  expect(rejectedReferralMessage(normalizeCode(" buYr1234 "), ownCodes)).toBe("referralSelfUse");
  expect(rejectedReferralMessage("MISSING1", ownCodes)).toBe("referralInvalid");
  expect(rejectedReferralMessage("BUYR1234", [])).toBe("referralInvalid");
  expect(rejectedReferralMessage("BUYR1234")).toBe("referralUseAnother");
});
