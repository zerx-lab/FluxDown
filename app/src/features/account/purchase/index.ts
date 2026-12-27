// 套餐购买与续费。只由 App.tsx 引入；商店版（App.store.tsx）的模块图里没有它，由 build-ui.ts 核对。
import { registerSheet } from "../../../shell";
import { setPurchaseEntry } from "../purchaseSlot";
import { PurchaseRow } from "./PurchaseRow";
import { PurchaseSheet } from "./PurchaseSheet";

declare module "../../../shell/routes" {
  interface Sheets {
    /** 选套餐、扫码付款。 */
    purchase: NoParams;
  }
}

export function registerPurchase(): void {
  registerSheet("purchase", PurchaseSheet, { hostScoped: true });
  setPurchaseEntry({ Row: PurchaseRow });
}
