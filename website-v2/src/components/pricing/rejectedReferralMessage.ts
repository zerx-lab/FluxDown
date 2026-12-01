import type { ReferralCode } from "@/lib/account/types";

/** Public checkout masks code ownership. Only the signed-in buyer's own list can identify self-use. */
export function rejectedReferralMessage(code: string, ownCodes?: readonly Pick<ReferralCode, "code">[]) {
  if (!ownCodes) return "referralUseAnother";
  return ownCodes.some((item) => item.code === code) ? "referralSelfUse" : "referralInvalid";
}
