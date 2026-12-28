// 来源：web/src（插件的设置校验、市场选版与排序、授权与风险、解析冲突、登录挑战、失败原因与图标）。只转发具名导出，不写逻辑；app 侧代码不得绕过本目录直接导入 web/src。

export {
  validateField, submitValue, initialFieldValue, rangeHint, localizedSettingField, localizedMarketEntry,
  MARKET_PAGE_SIZE, MARKET_MAX_AGE_MS, marketNeedsLoad, filterMarket, arrangeMarket, pageOf, latestPerPlugin,
  PRIVATE_SEARCH_MIN_ENTRIES, privateSearchVisible, filterPrivate, INITIAL_PRIVATE_CATALOG, beginPrivateLoad,
  failedPrivateLoad, privateSectionView, privateExpiryText,
  versionNewer, supportsMinAppVersion, marketAction, availableUpdate, isPrivateEntry, replacesLocalPlugin,
  installedVersionYanked, yankedLabelKey,
  permissionKeys, permissionsToConfirm, hostsToConfirm, riskOf, riskKeys, consentMatches, hasPendingConsent,
  postInstallConsent,
  conflictReport, siteResolution, conflictNotice, pluginDisplayName,
  isQrcodeChallenge, applyPluginAuthResponse, CHALLENGE_TEXT_LIMIT, dataImageChallengeSrc, truncateChallengeText,
  safeHttpUrl, formatBytes,
  marketReasonKey, pluginDiagnostic, pluginGlyphKind, parseFeedbackRepository,
} from "../../../web/src/pages/settings/sections/extensions/logic";
export type {
  FieldError, MarketLoadState, MarketSort, MarketAction, PrivateCatalogState, PrivateSectionView, ConsentSet,
  PostInstallConsent, PairConflict, SiteConflict, ConflictReport, SiteResolution, PluginAuthState,
  PluginGlyphKind,
} from "../../../web/src/pages/settings/sections/extensions/logic";
