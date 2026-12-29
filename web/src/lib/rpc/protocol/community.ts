// 社区加速（FluxLink）：镜像 native/protocol/src/community.rs。

/** 上传总速度上限的可设范围（字节/秒）。 */
export const COMMUNITY_UPLOAD_LIMIT_RANGE = [100_000, 1_000_000_000] as const;
/** 每日上传上限的可设范围（字节）；`0` 另表示不限。 */
export const COMMUNITY_DAILY_UPLOAD_RANGE = [100_000_000, 100_000_000_000_000] as const;

/** `agent.community.*` 的应答。 */
export interface CommunityStateDto {
  signedIn: boolean;
  /** 当前账号在本机开启了「帮助其他用户」。按账号保存，换账号后默认关闭。 */
  sharing?: boolean;
  /** 上传总速度上限（字节/秒），设备本地。 */
  uploadLimitBytes?: number;
  /** 每日上传上限（字节），`0` = 不限；设备本地。 */
  dailyUploadBytes?: number;
  /** 未登录时为空。 */
  account?: CommunityAccountDto | null;
  /** 这次没有读到云端，`account` 是 `updatedAtUnixMs` 时的数值。 */
  stale?: boolean;
}

export interface CommunityAccountDto {
  updatedAtUnixMs: number;
  /** 账号现在不能使用社区的原因。 */
  blocked?: CommunityBlockDto | null;
  /** 云端暂时读不到资格时为空，此时不加速。 */
  acceleration?: CommunityAccelerationDto | null;
  month: CommunityMonthDto;
}

export interface CommunityBlockDto {
  /** `disabled` / `banned` / `rollout`；其他值按不可用显示。 */
  reason: string;
  /** 运营者写给用户的封禁说明。 */
  message?: string | null;
  /** 封禁到期时刻（RFC 3339）；空 = 没有期限。 */
  expiresAt?: string | null;
}

export interface CommunityAccelerationDto {
  /** 现在能否使用别人的设备加速。 */
  available: boolean;
  /** `member` / `sharing` / `shared`；空 = 没有依据，规则尚未生效时 `available` 仍可能为 true。 */
  basis?: string | null;
  /** 近 7 天共享的分钟数。 */
  sharedMinutes?: number;
  /** 不共享时还能使用的分钟数。 */
  remainingMinutes?: number;
  /** 共享换加速的倍率（百分比）；`0` = 只有正在共享时才能使用，空 = 没有读到。 */
  exchangePercent?: number | null;
  /** 账号的其他设备已占满同时加速的名额时，给出这个上限：有空位之前本机用不上。 */
  deviceLimit?: number | null;
  /** 资格规则的生效日期（Unix 秒），还没有到时才给出。 */
  enforceAt?: number | null;
  /** 云端把本机算作正在共享。 */
  countedAsSharing?: boolean;
  /**
   * 没有算作正在共享的原因：`paused` / `offline` / `low_upload` / `suspended` / `no_content` /
   * `unproven`；其他值按「准备中」显示。
   */
  notCountedReason?: string | null;
}

/** 本自然月（UTC+08:00）与其他账号互相帮忙的合计；一次传输结束后才增加。 */
export interface CommunityMonthDto {
  /** 重新统计的时刻（RFC 3339）。 */
  resetsAt: string;
  uploadedBytes: number;
  downloadedBytes: number;
  timesHelped: number;
  previousUploadedBytes: number;
}

/** `agent.community.setSharing`。开启前须向用户说明会公开哪些信息、占用什么。 */
export interface CommunitySharingParams {
  enabled: boolean;
}

/** `agent.community.setLimits`。 */
export interface CommunityLimitsParams {
  uploadLimitBytes?: number;
  /** `0` = 不限。 */
  dailyUploadBytes?: number;
}

/** 一个含有社区数据的下载，供用户举报。 */
export interface CommunityFileDto {
  mappingId: string;
  /** 源站给出的文件名。 */
  fileName: string;
  receivedAtUnixMs: number;
}

/** `agent.community.files`：最近 30 天，新的在前。 */
export interface CommunityFilesDto {
  files: CommunityFileDto[];
}

/** `agent.community.report`。 */
export interface CommunityReportParams {
  mappingId: string;
  category: 'copyright' | 'malware' | 'illegal' | 'mismatch' | 'other';
  /** 1-2000 字。 */
  detail: string;
}
