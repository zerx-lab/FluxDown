// 购买入口的登记处。只有 `features/account/purchase` 登记它，商店版不引入那个目录，账户页因此没有购买入口。
import type { JSX } from "nsh";
import type { Membership } from "./model";

export interface PurchaseEntry {
  /** 套餐分组里的一行。 */
  Row: (props: { membership: Membership; readOnly: boolean }) => JSX.Element;
}

let registered: PurchaseEntry | null = null;

export function setPurchaseEntry(entry: PurchaseEntry): void {
  registered = entry;
}

export const purchaseEntry = (): PurchaseEntry | null => registered;
