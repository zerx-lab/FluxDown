// 账户：登录、资料、套餐与额度、登录设备、退出与注销。购买在 `purchase/`，由 App.tsx 单独登记。
import type { PickedImage } from "../../bridge";
import { t } from "../../i18n";
import { registerCommand, registerRoute, registerSheet, router } from "../../shell";
import { AccountPage } from "./AccountPage";
import { AvatarCropSheet } from "./AvatarCropSheet";
import { DeviceSheet } from "./DeviceSheet";
import { watchSession } from "./expiry";
import { EmailSheet, NicknameSheet, OriginIdSheet } from "./ProfileSheets";
import { DeleteAccountSheet, PasswordSheet } from "./SecuritySheets";
import { SignInSheet } from "./SignInSheet";

declare module "../../shell/routes" {
  interface Sheets {
    accountNickname: NoParams;
    accountOriginId: NoParams;
    accountEmail: NoParams;
    accountPassword: NoParams;
    deleteAccount: NoParams;
    /** 裁剪刚选好的头像。 */
    avatarCrop: { image: PickedImage };
    /** 登录了账号的一台设备；`id` 是 `CloudDevice.id`。 */
    accountDevice: { id: string };
  }
}

export function register(): void {
  registerRoute("account", AccountPage);
  registerSheet("signIn", SignInSheet, { hostScoped: true });
  registerSheet("accountNickname", NicknameSheet, { hostScoped: true });
  registerSheet("accountOriginId", OriginIdSheet, { hostScoped: true });
  registerSheet("accountEmail", EmailSheet, { hostScoped: true });
  registerSheet("accountPassword", PasswordSheet, { hostScoped: true });
  registerSheet("deleteAccount", DeleteAccountSheet, { hostScoped: true });
  registerSheet("avatarCrop", AvatarCropSheet, { hostScoped: true });
  registerSheet("accountDevice", DeviceSheet, { hostScoped: true });
  registerCommand({
    id: "account.open",
    title: () => t("settingsCatAccount"),
    icon: "user-round",
    keywords: () => t("appAccountAliases").split(","),
    run: () => router.push({ name: "account" }),
  });
  watchSession();
}
