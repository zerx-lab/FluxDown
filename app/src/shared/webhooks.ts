// 来源：web/src（Webhook 端点、模板预览与云端推送）。只转发具名导出，不写逻辑；app 侧代码不得绕过本目录直接导入 web/src。

export {
  ENDPOINTS_KEY, WEBHOOK_EVENTS, CLOUD_EVENTS, parseEndpoints, createEndpointsWriter, latestDelivery,
  testReport, NO_DELIVERIES, selectDeliveries,
} from "../../../web/src/pages/webhooks/endpoints";
export type { EndpointSpec, TestReport } from "../../../web/src/pages/webhooks/endpoints";

export {
  PRESET_CUSTOM, DEFAULT_EVENTS, formEncode, renderPreview, resolveServerChanUrl, urlErrorKey, urlHintKey,
  generateSecret, previewBody, previewRequest,
} from "../../../web/src/pages/webhooks/template";

export {
  defaultPushTab, effectivePushTab, pageDescKey, CLOUD_KINDS, channelGridClass, kindMeta,
  DEFAULT_CLOUD_EVENTS, channelState, isCloudEnabled, showKindSuffix, buildChannelCards, addOptions,
  channelLimitReached, addDisabledReason, usageMeter, quotaStatus, formatShortTime, privacyFieldKeys,
  canSaveChannel, EMAIL_MAX_ADDRESSES, isValidEmailAddress, isSameEmail, isValidEmailCode, initialEmailList,
  isAccountEmail, newEmailStatus, canAddMoreEmails, isReaddingAccount, canSendEmailCode, canVerifyEmail,
  addEmail, removeEmail, emailTargetLine, notifyErrorText, deliveryView, mergeDeliveries, visibleDeliveries,
  nextDeliveriesCursor, testTargets,
} from "../../../web/src/pages/webhooks/cloudLogic";
export type {
  PushTab, CloudKind, KindMeta, ChannelState, ChannelCardModel, AddOption, UsageMeter, QuotaStatus,
  NewEmailStatus, ErrorText, DeliveryTone, DeliveryView,
} from "../../../web/src/pages/webhooks/cloudLogic";
