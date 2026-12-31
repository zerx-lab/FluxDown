// agent.* 方法：每个包装器接收与 wire 完全一致的 params 对象，返回 wire 结果。
// 仅限 Web 可用的方法（不含读写宿主机路径的 platform.* / installFile / exportLogs 等）。

import type { RpcCall } from '../call';
import { METHOD } from '../protocol';
import type {
  SubscriptionCredentialParams,
  SubscriptionCredentialResult,
  SubscriptionFolder,
  AssistantAskParams,
  AssistantAskResult,
  AssistantClearedSessions,
  AssistantConfirmParams,
  AssistantIssueDto,
  AssistantIssueParams,
  AssistantRateParams,
  AssistantSessionDetail,
  AssistantSessionIdParams,
  AssistantSessionPage,
  AssistantSessionsParams,
  AssistantSessionDto,
  AssistantRenameParams,
  AssistantExportParams,
  AssistantExportResult,
  AssistantAttachmentParams,
  AssistantAttachmentResult,
  AssistantStateDto,
  CloudNotifyChannelCreateParams,
  CloudNotifyChannelDto,
  CloudNotifyChannelIdParams,
  CloudNotifyChannelUpdateParams,
  CloudNotifyDeliveriesPage,
  CloudNotifyEmailCodeParams,
  CloudNotifyEmailCodeResult,
  CloudNotifyEmailVerifyParams,
  CloudNotifyDeliveriesParams,
  CloudNotifyPrivacyParams,
  CloudNotifyReportingParams,
  CloudNotifyStateDto,
  CloudNotifyTelegramBindDto,
  CloudNotifyTelegramBindStatusDto,
  CloudNotifyTelegramBindStatusParams,
  CloudNotifyTestResult,
  CommunityFilesDto,
  CommunityLimitsParams,
  CommunityReportParams,
  CommunitySharingParams,
  CommunityStateDto,
  AgentLoginResult,
  AgentSessionDto,
  CaptureCreateGroupParams,
  CapturePreviewParams,
  CaptureResolveParams,
  CaptureResolveResult,
  CaptureSubmitParams,
  CaptureSubmitResult,
  CreateGroupResponse,
  ChangeEmailParams,
  ChangePasswordParams,
  DeleteAccountParams,
  ChangeNicknameParams,
  ProfileAvatarSetParams,
  ChangeOriginIdParams,
  CheckOriginIdParams,
  CloudDevice,
  CloudOrder,
  CloudPlan,
  CloudProfile,
  CloudReferralCode,
  CloudReferralCodesResult,
  CloudReferralRecordsResult,
  CloudReferralSummary,
  CloudReferralValidateResult,
  InstalledPlugin,
  PrivatePluginInstallRequest,
  PrivatePluginListDto,
  SniffRulesDto,
  SniffRulesQueryParams,
  PluginFavoriteResultDto,
  PluginFavoriteSetRequest,
  PluginFavoritesDto,
  DeviceIdParams,
  DeviceRenameParams,
  DiagnosticRepairParams,
  DiagnosticsReportDto,
  DownloadDiagnosticCheck,
  DownloadDiagnosticPlan,
  DownloadDiagnosticReport,
  GatewayPatchParams,
  GatewayRevealTokenResult,
  GatewayStatusDto,
  JsonValue,
  LoginParams,
  LoginVerifyParams,
  LogPathsDto,
  OkResult,
  OrderCreateParams,
  OrderGetParams,
  OriginIdCheckResult,
  PageParams,
  PendingCaptureDto,
  PowerArmParams,
  PowerArmResult,
  PreferencesPatchParams,
  PreferencesPatchResult,
  RandomOriginIdResult,
  ReferralCreateCodeParams,
  ReferralDeleteCodeParams,
  ReferralListRecordsParams,
  ReferralValidateParams,
  RegisterParams,
  RegisterVerifyParams,
  LinkAddressParams,
  LinkApproveParams,
  LinkControlCredentialDto,
  LinkControlCredentialParams,
  LinkDeviceInfo,
  LinkDeviceParams,
  LinkDiscoveredPeer,
  LinkDiscoveryParams,
  LinkInterfaceSetParams,
  LinkStopPairingParams,
  LinkDispatchParams,
  LinkDispatchResult,
  LinkPairBeginParams,
  LinkPairBeginResponse,
  LinkPairFinishParams,
  LinkPairFinishResponse,
  LinkRenameParams,
  LinkNetworkDto,
  LinkPairingCodeDto,
  RemoteCommandManyParams,
  RemoteCommandManyResult,
  RemoteCommandParams,
  RemoteDispatchParams,
  RemoteDispatchResult,
  RemoteTaskDto,
  ResolvePreviewResponse,
  ResetPasswordParams,
  SendCodeParams,
  SendNewEmailCodeParams,
  SyncAcceptPendingParams,
  SyncBulkParams,
  SyncBulkPlanDto,
  SyncCollectionPolicyParams,
  SyncHistoryEntryDto,
  SyncHistoryRevertParams,
  SyncLocalOnlyParams,
  SyncPendingDto,
  SyncPendingIdParams,
  SyncScopeDto,
  SyncStatusDto,
  TtlResult,
  UpdateCheckParams,
  UpdateStatusDto,
  VerifyCodeParams,
} from '../protocol';

/** 对端用户有 60s 决策窗口，服务端最长等待 70s。 */
const PAIR_FINISH_TIMEOUT_MS = 75_000;
/**
 * Doctor 会真实写入保存目录并运行组件：agent 等 daemon 动态探测最长 30s、修复组件后再探测
 * 同样 30s，再叠加其余检查。留出余量，确保报告（含 `permission_probe` 超时那一行）先于客户端
 * 超时到达。
 */
const DIAGNOSTICS_TIMEOUT_MS = 60_000;
/** 覆盖 / 恢复要逐项读写本机配置与云端，留出比默认更长的时间。 */
const SYNC_BULK_TIMEOUT_MS = 60_000;

const session = (call: RpcCall) => ({
  /** 当前会话；未登录为 null。 */
  get: () => call<AgentSessionDto | null>(METHOD.AGENT_SESSION_GET),
});

const auth = (call: RpcCall) => ({
  /** 发码并建 pending 用户；结果一般为 `deviceVerificationRequired`（`ttlSeconds` 为验证码有效期）。 */
  register: (params: RegisterParams) => call<AgentLoginResult>(METHOD.AGENT_AUTH_REGISTER, params),
  registerVerify: (params: RegisterVerifyParams) =>
    call<AgentLoginResult>(METHOD.AGENT_AUTH_REGISTER_VERIFY, params),
  login: (params: LoginParams) => call<AgentLoginResult>(METHOD.AGENT_AUTH_LOGIN, params),
  /** 新设备验证码登录，重新校验密码并消费验证码。 */
  loginVerify: (params: LoginVerifyParams) =>
    call<AgentLoginResult>(METHOD.AGENT_AUTH_LOGIN_VERIFY, params),
  sendCode: (params: SendCodeParams) => call<TtlResult>(METHOD.AGENT_AUTH_SEND_CODE, params),
  verifyCode: (params: VerifyCodeParams) =>
    call<AgentLoginResult>(METHOD.AGENT_AUTH_VERIFY_CODE, params),
  logout: () => call<OkResult>(METHOD.AGENT_AUTH_LOGOUT),
  refreshProfile: () => call<CloudProfile>(METHOD.AGENT_AUTH_REFRESH_PROFILE),
  /** 向该邮箱发送重置密码验证码；未注册邮箱同样成功（防枚举）。 */
  sendPasswordResetCode: (params: SendCodeParams) =>
    call<TtlResult>(METHOD.AGENT_AUTH_SEND_PASSWORD_RESET_CODE, params),
  /** 重置成功后该账号全部设备会话失效，需用新密码重新登录。 */
  resetPassword: (params: ResetPasswordParams) => call<OkResult>(METHOD.AGENT_AUTH_RESET_PASSWORD, params),
});

const profile = (call: RpcCall) => ({
  sendEmailCode: () => call<TtlResult>(METHOD.AGENT_PROFILE_SEND_EMAIL_CODE),
  sendNewEmailCode: (params: SendNewEmailCodeParams) =>
    call<TtlResult>(METHOD.AGENT_PROFILE_SEND_NEW_EMAIL_CODE, params),
  changeEmail: (params: ChangeEmailParams) =>
    call<CloudProfile>(METHOD.AGENT_PROFILE_CHANGE_EMAIL, params),
  randomOriginId: () => call<RandomOriginIdResult>(METHOD.AGENT_PROFILE_RANDOM_ORIGIN_ID),
  checkOriginId: (params: CheckOriginIdParams) =>
    call<OriginIdCheckResult>(METHOD.AGENT_PROFILE_CHECK_ORIGIN_ID, params),
  changeOriginId: (params: ChangeOriginIdParams) =>
    call<CloudProfile>(METHOD.AGENT_PROFILE_CHANGE_ORIGIN_ID, params),
  changeNickname: (params: ChangeNicknameParams) =>
    call<CloudProfile>(METHOD.AGENT_PROFILE_CHANGE_NICKNAME, params),
  /** 上传自定义头像（agent 居中裁方并缩小后上传）；同时推送 `SessionChanged`。 */
  setAvatar: (params: ProfileAvatarSetParams) =>
    call<AgentSessionDto>(METHOD.AGENT_PROFILE_SET_AVATAR, params),
  /** 移除自定义头像，回到首字母头像。 */
  clearAvatar: () => call<AgentSessionDto>(METHOD.AGENT_PROFILE_CLEAR_AVATAR),
  /** 向当前绑定邮箱发送修改密码验证码。 */
  sendPasswordCode: () => call<TtlResult>(METHOD.AGENT_PROFILE_SEND_PASSWORD_CODE),
  /** 成功后其他设备会话失效，本设备保持登录并返回最新资料。 */
  changePassword: (params: ChangePasswordParams) =>
    call<CloudProfile>(METHOD.AGENT_PROFILE_CHANGE_PASSWORD, params),
  /** 向当前绑定邮箱发送注销账号验证码。 */
  sendDeleteCode: () => call<TtlResult>(METHOD.AGENT_PROFILE_SEND_DELETE_CODE),
  /** 永久删除云端账号，成功后清除本机会话（不发 `sessionRevoked`）。 */
  deleteAccount: (params: DeleteAccountParams) => call<OkResult>(METHOD.AGENT_PROFILE_DELETE_ACCOUNT, params),
});

const gateway = (call: RpcCall) => ({
  get: () => call<GatewayStatusDto>(METHOD.AGENT_GATEWAY_GET),
  patch: (params: GatewayPatchParams) =>
    call<GatewayStatusDto>(METHOD.AGENT_GATEWAY_PATCH, params),
  /** 展示/复制用户 token；未配置为空串。 */
  revealToken: () => call<GatewayRevealTokenResult>(METHOD.AGENT_GATEWAY_REVEAL_TOKEN),
});

const device = (call: RpcCall) => ({
  /** FluxCloud 原样响应 `{ devices }`，同时会刷新快照中的 cloudDevices。 */
  list: () => call<{ devices: CloudDevice[] }>(METHOD.AGENT_DEVICE_LIST),
  rename: (params: DeviceRenameParams) => call<CloudDevice>(METHOD.AGENT_DEVICE_RENAME, params),
  /** FluxCloud 原样响应（结构未固定）；删除当前设备会同时清除本机会话。 */
  delete: (params: DeviceIdParams) => call<JsonValue>(METHOD.AGENT_DEVICE_DELETE, params),
  /** 让同账号另一台在线设备下线释放在线名额（不删除设备）；不能对本机调用。 */
  disconnect: (params: DeviceIdParams) => call<OkResult>(METHOD.AGENT_DEVICE_DISCONNECT, params),
});

const preferences = (call: RpcCall) => ({
  patch: (params: PreferencesPatchParams) =>
    call<PreferencesPatchResult>(METHOD.AGENT_PREFERENCES_PATCH, params),
});

const sync = (call: RpcCall) => ({
  get: () => call<SyncStatusDto>(METHOD.AGENT_SYNC_GET),
  enable: () => call<OkResult>(METHOD.AGENT_SYNC_ENABLE),
  disable: () => call<OkResult>(METHOD.AGENT_SYNC_DISABLE),
  now: () => call<OkResult>(METHOD.AGENT_SYNC_NOW),
  /** 把同步目录键设为本设备专属 / 恢复同步。 */
  setLocalOnly: (params: SyncLocalOnlyParams) =>
    call<SyncStatusDto>(METHOD.AGENT_SYNC_SET_LOCAL_ONLY, params),
  /** 同步范围树（组 → 项 → 成员），不含任何设置值。 */
  scope: () => call<SyncScopeDto>(METHOD.AGENT_SYNC_SCOPE),
  /** 集合的入站 / 删除策略（设备本地）。 */
  setCollectionPolicy: (params: SyncCollectionPolicyParams) =>
    call<SyncStatusDto>(METHOD.AGENT_SYNC_SET_COLLECTION_POLICY, params),
  /** 待处理项：待补填凭据、等待授权、需要插件、新成员待确认、批量删除待确认。 */
  pending: () => call<SyncPendingDto[]>(METHOD.AGENT_SYNC_PENDING),
  acceptPending: (params: SyncAcceptPendingParams) =>
    call<SyncStatusDto>(METHOD.AGENT_SYNC_ACCEPT_PENDING, params),
  /** 忽略一条待处理项（成员改为本机专属）。 */
  dismissPending: (params: SyncPendingIdParams) =>
    call<SyncStatusDto>(METHOD.AGENT_SYNC_DISMISS_PENDING, params),
  /** 以本机覆盖云端；`dryRun` 只返回变更清单。 */
  overwriteCloud: (params: SyncBulkParams) =>
    call<SyncBulkPlanDto>(METHOD.AGENT_SYNC_OVERWRITE_CLOUD, params, { timeoutMs: SYNC_BULK_TIMEOUT_MS }),
  /** 以云端恢复本机；`dryRun` 只返回变更清单。 */
  restoreFromCloud: (params: SyncBulkParams) =>
    call<SyncBulkPlanDto>(METHOD.AGENT_SYNC_RESTORE_FROM_CLOUD, params, { timeoutMs: SYNC_BULK_TIMEOUT_MS }),
  /** 最近应用到本机的云端变更（最多 100 条，不含值）。 */
  history: () => call<SyncHistoryEntryDto[]>(METHOD.AGENT_SYNC_HISTORY),
  /** 撤销一条变更记录（恢复变更前的本机值并推送）。 */
  revert: (params: SyncHistoryRevertParams) =>
    call<SyncStatusDto>(METHOD.AGENT_SYNC_REVERT, params),
});

const link = (call: RpcCall) => ({
  /** 展示本机配对码并开始广播。 */
  pairingCode: () => call<LinkPairingCodeDto>(METHOD.AGENT_LINK_PAIRING_CODE),
  stopPairing: (params?: LinkStopPairingParams) => call<OkResult>(METHOD.AGENT_LINK_STOP_PAIRING, params),
  interfaceSet: (params: LinkInterfaceSetParams) => call<LinkNetworkDto>(METHOD.AGENT_LINK_INTERFACE_SET, params),
  discoverySet: (params: LinkDiscoveryParams) =>
    call<OkResult>(METHOD.AGENT_LINK_DISCOVERY_SET, params),
  probe: (params: LinkAddressParams) => call<LinkDiscoveredPeer>(METHOD.AGENT_LINK_PROBE, params),
  pairBegin: (params: LinkPairBeginParams) =>
    call<LinkPairBeginResponse>(METHOD.AGENT_LINK_PAIR_BEGIN, params),
  pairFinish: (params: LinkPairFinishParams) =>
    call<LinkPairFinishResponse>(METHOD.AGENT_LINK_PAIR_FINISH, params, { timeoutMs: PAIR_FINISH_TIMEOUT_MS }),
  approve: (params: LinkApproveParams) => call<OkResult>(METHOD.AGENT_LINK_APPROVE, params),
  remove: (params: LinkDeviceParams) => call<OkResult>(METHOD.AGENT_LINK_REMOVE, params),
  rename: (params: LinkRenameParams) => call<LinkDeviceInfo>(METHOD.AGENT_LINK_RENAME, params),
  refresh: () => call<LinkDeviceInfo[]>(METHOD.AGENT_LINK_REFRESH),
  controlCredential: (params: LinkControlCredentialParams) =>
    call<LinkControlCredentialDto>(METHOD.AGENT_LINK_CONTROL_CREDENTIAL, params),
  dispatch: (params: LinkDispatchParams) =>
    call<LinkDispatchResult>(METHOD.AGENT_LINK_DISPATCH, params),
});

const remote = (call: RpcCall) => ({
  list: () => call<RemoteTaskDto[]>(METHOD.AGENT_REMOTE_LIST),
  reconnect: () => call<{ accepted: boolean }>(METHOD.AGENT_REMOTE_RECONNECT),
  dispatch: (params: RemoteDispatchParams) =>
    call<RemoteDispatchResult>(METHOD.AGENT_REMOTE_DISPATCH, params),
  command: (params: RemoteCommandParams) => call<OkResult>(METHOD.AGENT_REMOTE_COMMAND, params),
  commandMany: (params: RemoteCommandManyParams) =>
    call<RemoteCommandManyResult>(METHOD.AGENT_REMOTE_COMMAND_MANY, params),
});

const plan = (call: RpcCall) => ({
  /** 公开套餐目录（含下架但仍展示的套餐）。 */
  list: () => call<CloudPlan[]>(METHOD.AGENT_PLAN_LIST),
});

const order = (call: RpcCall) => ({
  create: (params: OrderCreateParams) => call<CloudOrder>(METHOD.AGENT_ORDER_CREATE, params),
  get: (params: OrderGetParams) => call<CloudOrder>(METHOD.AGENT_ORDER_GET, params),
  /** 本人订单，创建时间倒序，最多 20 条。 */
  list: () => call<CloudOrder[]>(METHOD.AGENT_ORDER_LIST),
});

const referral = (call: RpcCall) => ({
  summary: () => call<CloudReferralSummary>(METHOD.AGENT_REFERRAL_SUMMARY),
  listCodes: (params?: PageParams) =>
    call<CloudReferralCodesResult>(METHOD.AGENT_REFERRAL_LIST_CODES, params),
  createCode: (params?: ReferralCreateCodeParams) =>
    call<CloudReferralCode>(METHOD.AGENT_REFERRAL_CREATE_CODE, params),
  /** FluxCloud 原样响应（结构未固定）。 */
  deleteCode: (params: ReferralDeleteCodeParams) =>
    call<JsonValue>(METHOD.AGENT_REFERRAL_DELETE_CODE, params),
  listRecords: (params?: ReferralListRecordsParams) =>
    call<CloudReferralRecordsResult>(METHOD.AGENT_REFERRAL_LIST_RECORDS, params),
  validate: (params: ReferralValidateParams) =>
    call<CloudReferralValidateResult>(METHOD.AGENT_REFERRAL_VALIDATE, params),
});

const pluginFavorite = (call: RpcCall) => ({
  list: () => call<PluginFavoritesDto>(METHOD.AGENT_PLUGIN_FAVORITE_LIST),
  set: (params: PluginFavoriteSetRequest) =>
    call<PluginFavoriteResultDto>(METHOD.AGENT_PLUGIN_FAVORITE_SET, params),
});

/** 慢调用：agent 取票据 → 拉包 → 校验 → daemon 安装，与 `daemon.plugin.marketInstall` 同量级。 */
const PRIVATE_INSTALL_TIMEOUT_MS = 120_000;

/** FluxCloud 私有插件商店：目录（未登录 `signedIn=false`）与安装。 */
const privatePlugin = (call: RpcCall) => ({
  list: () => call<PrivatePluginListDto>(METHOD.AGENT_PRIVATE_PLUGIN_LIST),
  install: (params: PrivatePluginInstallRequest) =>
    call<InstalledPlugin>(METHOD.AGENT_PRIVATE_PLUGIN_INSTALL, params, { timeoutMs: PRIVATE_INSTALL_TIMEOUT_MS }),
});

/** FluxCloud 的嗅探规则缓存，移动端内置浏览器用；规则包由扩展的 `validatePack` 校验。 */
const sniffRules = (call: RpcCall) => ({
  query: (params: SniffRulesQueryParams) => call<SniffRulesDto>(METHOD.AGENT_SNIFF_RULES_QUERY, params),
});

const capture = (call: RpcCall) => ({
  submit: (params: CaptureSubmitParams) =>
    call<CaptureSubmitResult>(METHOD.AGENT_CAPTURE_SUBMIT, params),
  /** 等待确认的外部捕获队列。 */
  list: () => call<PendingCaptureDto[]>(METHOD.AGENT_CAPTURE_LIST),
  resolve: (params: CaptureResolveParams) =>
    call<CaptureResolveResult>(METHOD.AGENT_CAPTURE_RESOLVE, params),
  /** 保留浏览器上下文的只读预解析，不消费捕获事务。 */
  preview: (params: CapturePreviewParams) =>
    call<ResolvePreviewResponse>(METHOD.AGENT_CAPTURE_PREVIEW, params, { timeoutMs: 90_000 }),
  createGroup: (params: CaptureCreateGroupParams) =>
    call<CreateGroupResponse>(METHOD.AGENT_CAPTURE_CREATE_GROUP, params),
});

const downloadDiagnostics = (call: RpcCall) => ({
  snapshot: (params: { taskId?: string }) =>
    call<DownloadDiagnosticReport>(METHOD.AGENT_DOWNLOAD_DIAGNOSTICS_SNAPSHOT, params),
  plan: (params: { reportId: string; checks: DownloadDiagnosticCheck[] }) =>
    call<DownloadDiagnosticPlan>(METHOD.AGENT_DOWNLOAD_DIAGNOSTICS_PLAN, params),
  run: (params: { ticket: string }) =>
    call<DownloadDiagnosticReport>(METHOD.AGENT_DOWNLOAD_DIAGNOSTICS_RUN, params, { timeoutMs: 30_000 }),
  cancel: (params: { ticket: string }) =>
    call<null>(METHOD.AGENT_DOWNLOAD_DIAGNOSTICS_CANCEL, params),
});

const subscription = (call: RpcCall) => ({
  folders: () => call<{ folders: SubscriptionFolder[]; remoteDirectories?: boolean }>(METHOD.AGENT_SUBSCRIPTION_FOLDERS, {}),
  credential: (params: SubscriptionCredentialParams) =>
    call<SubscriptionCredentialResult>(METHOD.AGENT_SUBSCRIPTION_CREDENTIAL, params),
});

const diagnostics = (call: RpcCall) => ({
  run: () =>
    call<DiagnosticsReportDto>(METHOD.AGENT_DIAGNOSTICS_RUN, undefined, {
      timeoutMs: DIAGNOSTICS_TIMEOUT_MS,
    }),
  /** 成功返回 `{ ok: true }` 或所转发 daemon RPC 的结果（`refreshTrackers` 等）。 */
  repair: (params: DiagnosticRepairParams) =>
    call<JsonValue>(METHOD.AGENT_DIAGNOSTICS_REPAIR, params, {
      timeoutMs: DIAGNOSTICS_TIMEOUT_MS,
    }),
  logPaths: () => call<LogPathsDto>(METHOD.AGENT_DIAGNOSTICS_LOG_PATHS),
});

const update = (call: RpcCall) => ({
  check: (params?: UpdateCheckParams) => call<UpdateStatusDto>(METHOD.AGENT_UPDATE_CHECK, params),
  download: () => call<UpdateStatusDto>(METHOD.AGENT_UPDATE_DOWNLOAD),
  install: () => call<UpdateStatusDto>(METHOD.AGENT_UPDATE_INSTALL),
  cancel: () => call<UpdateStatusDto>(METHOD.AGENT_UPDATE_CANCEL),
});

const power = (call: RpcCall) => ({
  /** One-shot completion or low-speed power action; lowSpeed requires download work and allows 30 seconds to cancel. */
  arm: (params: PowerArmParams) => call<PowerArmResult>(METHOD.AGENT_POWER_ARM, params),
  disarm: () => call<OkResult>(METHOD.AGENT_POWER_DISARM),
});

const cloudNotify = (call: RpcCall) => ({
  /** 读本机缓存；过期时 agent 后台刷新并经 `cloudNotifyChanged` 推送。 */
  get: () => call<CloudNotifyStateDto>(METHOD.AGENT_CLOUD_NOTIFY_GET),
  refresh: () => call<CloudNotifyStateDto>(METHOD.AGENT_CLOUD_NOTIFY_REFRESH),
  setReporting: (params: CloudNotifyReportingParams) =>
    call<CloudNotifyStateDto>(METHOD.AGENT_CLOUD_NOTIFY_SET_REPORTING, params),
  setPrivacy: (params: CloudNotifyPrivacyParams) =>
    call<CloudNotifyStateDto>(METHOD.AGENT_CLOUD_NOTIFY_SET_PRIVACY, params),
  createChannel: (params: CloudNotifyChannelCreateParams) =>
    call<CloudNotifyChannelDto>(METHOD.AGENT_CLOUD_NOTIFY_CREATE_CHANNEL, params),
  updateChannel: (params: CloudNotifyChannelUpdateParams) =>
    call<CloudNotifyChannelDto>(METHOD.AGENT_CLOUD_NOTIFY_UPDATE_CHANNEL, params),
  deleteChannel: (params: CloudNotifyChannelIdParams) =>
    call<OkResult>(METHOD.AGENT_CLOUD_NOTIFY_DELETE_CHANNEL, params),
  /** 同步发送一条测试消息（不计额度）。 */
  testChannel: (params: CloudNotifyChannelIdParams) =>
    call<CloudNotifyTestResult>(METHOD.AGENT_CLOUD_NOTIFY_TEST_CHANNEL, params),
  telegramBindStart: () => call<CloudNotifyTelegramBindDto>(METHOD.AGENT_CLOUD_NOTIFY_TELEGRAM_BIND_START),
  telegramBindStatus: (params: CloudNotifyTelegramBindStatusParams) =>
    call<CloudNotifyTelegramBindStatusDto>(METHOD.AGENT_CLOUD_NOTIFY_TELEGRAM_BIND_STATUS, params),
  deliveries: (params?: CloudNotifyDeliveriesParams) =>
    call<CloudNotifyDeliveriesPage>(METHOD.AGENT_CLOUD_NOTIFY_DELIVERIES, params),
  sendEmailCode: (params: CloudNotifyEmailCodeParams) =>
    call<CloudNotifyEmailCodeResult>(METHOD.AGENT_CLOUD_NOTIFY_SEND_EMAIL_CODE, params),
  verifyEmail: (params: CloudNotifyEmailVerifyParams) =>
    call<OkResult>(METHOD.AGENT_CLOUD_NOTIFY_VERIFY_EMAIL, params),
});

/** 社区加速：仅当 hello 带 `agent.community` 能力时可用。 */
const community = (call: RpcCall) => ({
  get: () => call<CommunityStateDto>(METHOD.AGENT_COMMUNITY_GET),
  files: () => call<CommunityFilesDto>(METHOD.AGENT_COMMUNITY_FILES),
  report: (params: CommunityReportParams) => call<unknown>(METHOD.AGENT_COMMUNITY_REPORT, params),
  refresh: () => call<CommunityStateDto>(METHOD.AGENT_COMMUNITY_REFRESH),
  setSharing: (params: CommunitySharingParams) => call<CommunityStateDto>(METHOD.AGENT_COMMUNITY_SET_SHARING, params),
  setLimits: (params: CommunityLimitsParams) => call<CommunityStateDto>(METHOD.AGENT_COMMUNITY_SET_LIMITS, params),
});

/** AI 助手（FluxCloud 代理的模型对话）：执行经 `assistantChanged` 推送，历史会话按需从云端读取。 */
const assistant = (call: RpcCall) => ({
  /** 读本机缓存；配置过期时 agent 后台刷新并经 `assistantChanged` 推送。 */
  get: () => call<AssistantStateDto>(METHOD.AGENT_ASSISTANT_GET),
  /** 立即向 FluxCloud 拉取配置。 */
  refresh: () => call<AssistantStateDto>(METHOD.AGENT_ASSISTANT_REFRESH),
  sessions: (params?: AssistantSessionsParams) => call<AssistantSessionPage>(METHOD.AGENT_ASSISTANT_SESSIONS, params),
  session: (params: AssistantSessionIdParams) => call<AssistantSessionDetail>(METHOD.AGENT_ASSISTANT_SESSION, params),
  /** 删除会话（只在用户侧隐藏，云端保留；进行中的执行先取消）。 */
  deleteSession: (params: AssistantSessionIdParams) => call<OkResult>(METHOD.AGENT_ASSISTANT_DELETE_SESSION, params),
  /** 清空本人全部会话（只在用户侧隐藏，云端保留；进行中的执行先取消）。 */
  clearSessions: () => call<AssistantClearedSessions>(METHOD.AGENT_ASSISTANT_CLEAR_SESSIONS),
  /** 提问：`channel` 由调用方显式给出（Web 为 `web`）；执行随后经 `assistantChanged` 推送。 */
  ask: (params: AssistantAskParams) => call<AssistantAskResult>(METHOD.AGENT_ASSISTANT_ASK, params),
  cancel: (params: AssistantSessionIdParams) => call<OkResult>(METHOD.AGENT_ASSISTANT_CANCEL, params),
  /** 批准 / 拒绝一次非只读客户端工具调用。 */
  confirm: (params: AssistantConfirmParams) => call<OkResult>(METHOD.AGENT_ASSISTANT_CONFIRM, params),
  rate: (params: AssistantRateParams) => call<OkResult>(METHOD.AGENT_ASSISTANT_RATE, params),
  /** 确认提交云端起草的问题单（可改标题与正文）。 */
  confirmIssue: (params: AssistantIssueParams) => call<AssistantIssueDto>(METHOD.AGENT_ASSISTANT_CONFIRM_ISSUE, params),
  discardIssue: (params: AssistantIssueParams) => call<OkResult>(METHOD.AGENT_ASSISTANT_DISCARD_ISSUE, params),
  /** 给会话改名（标题去首尾空白后 1–`ASSISTANT_MAX_TITLE_CHARS` 字符）。 */
  renameSession: (params: AssistantRenameParams) => call<AssistantSessionDto>(METHOD.AGENT_ASSISTANT_RENAME_SESSION, params),
  /** 导出会话（云端生成 Markdown / JSON，UI 负责下载）。 */
  exportSession: (params: AssistantExportParams) => call<AssistantExportResult>(METHOD.AGENT_ASSISTANT_EXPORT_SESSION, params),
  /** 读取本人会话里的提问图片（`AssistantMessageDto.images` 的附件 ID → `data:` URL）。 */
  attachment: (params: AssistantAttachmentParams) => call<AssistantAttachmentResult>(METHOD.AGENT_ASSISTANT_ATTACHMENT, params),
});


// 桌面集成：在 agent 所在主机上打开 / 定位任务产物。仅当本连接的 hello 带
// `agent.openTaskFiles` 能力时可用（见 downloads/model/actions.ts）；否则 agent 返回 Unsupported。
// `copyTaskFiles` 另需 `agent.copyTaskFiles` 能力。
const platform = (call: RpcCall) => ({
  openTask: (params: { taskId: string }) => call<OkResult>(METHOD.AGENT_PLATFORM_OPEN_TASK, params),
  revealTask: (params: { taskId: string }) =>
    call<OkResult>(METHOD.AGENT_PLATFORM_REVEAL_TASK, params),
  /** 产物整体写入主机剪贴板；任一产物不在磁盘上 → `notFound`，不写半份。 */
  copyTaskFiles: (params: { taskIds: string[] }) =>
    call<OkResult>(METHOD.AGENT_PLATFORM_COPY_TASK_FILES, params),
});

export const createAgentMethods = (call: RpcCall) => ({
  subscription: subscription(call),
  session: session(call),
  auth: auth(call),
  profile: profile(call),
  gateway: gateway(call),
  device: device(call),
  preferences: preferences(call),
  sync: sync(call),
  link: link(call),
  remote: remote(call),
  plan: plan(call),
  order: order(call),
  referral: referral(call),
  pluginFavorite: pluginFavorite(call),
  privatePlugin: privatePlugin(call),
  sniffRules: sniffRules(call),
  capture: capture(call),
  downloadDiagnostics: downloadDiagnostics(call),
  diagnostics: diagnostics(call),
  update: update(call),
  power: power(call),
  cloudNotify: cloudNotify(call),
  community: community(call),
  assistant: assistant(call),
  platform: platform(call),
});
