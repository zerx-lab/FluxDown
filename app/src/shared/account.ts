// 来源：web/src（账户：密码与资料规则、验证码冷却、头像裁剪、设备排序、会话失效文案）。只转发具名导出，不写逻辑；app 侧代码不得绕过本目录直接导入 web/src。
// 购买规则单独放在 `billing.ts`：商店版的模块图里不能有它。

export {
  MIN_ZOOM, MAX_ZOOM, clampCrop, cropZoom, displayScale, initialCrop, panCrop, viewTransform, zoomCrop,
} from "../../../web/src/pages/settings/sections/account/avatarCrop";
export type { ImageSize } from "../../../web/src/pages/settings/sections/account/avatarCrop";

export { avatarErrorKey, avatarSizeAcceptable } from "../../../web/src/pages/settings/sections/account/avatarUpload";

export { sortedDevices } from "../../../web/src/pages/settings/sections/account/deviceList";

export { newPasswordErrorKey, passwordLength, MIN_PASSWORD_CHARS } from "../../../web/src/pages/settings/sections/account/passwordRules";

export { badgeText } from "../../../web/src/pages/settings/sections/account/planBadgeText";

export {
  canEditOriginId, OriginIdEditor, parseOriginId, trimmedNickname, validNickname,
} from "../../../web/src/pages/settings/sections/account/profileEditing";

export {
  emailOldCodeKey, forgetCode, passwordCodeKey, recallCode, rememberCode, restoreCode,
} from "../../../web/src/pages/settings/sections/account/sentCodes";

export { sessionRevokedKey } from "../../../web/src/pages/settings/sections/account/sessionNotice";
