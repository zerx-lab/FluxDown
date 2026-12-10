// FluxCloud 离线下载（native/protocol/src/cloud_offline.rs，`agent.offline.*`）。

import type { ErrorReason } from './error';

export interface OfflineVisibilityDto {
  release: boolean;
  development: boolean;
}

/** 来源种类；`unknown` 为对端发送了本端不认识的种类。 */
export type OfflineSourceKind = 'http' | 'magnet' | 'torrent' | 'unknown';

/** 新建时 `http` / `magnet` 给 `url`，`torrent` 给 `torrentBase64`（标准 base64，解码后 ≤ 4 MiB）；任务视图只回显 `url`。 */
export interface OfflineSourceDto {
  kind: OfflineSourceKind;
  url?: string | null;
  torrentBase64?: string | null;
  /** 视频 + 音频分轨来源的音频地址（只对 `http` 有效，只在新建时发送）。 */
  audioUrl?: string | null;
}

/** 离线任务阶段；`unknown` 按进行中展示。 */
export type OfflinePhase =
  | 'queued'
  | 'probing'
  | 'fetching'
  | 'uploading'
  | 'finalizing'
  | 'done'
  | 'failed'
  | 'canceled'
  | 'unknown';

/** 任务已结束（完成 / 失败 / 取消），状态不再变化。 */
export function isOfflinePhaseTerminal(phase: OfflinePhase): boolean {
  return phase === 'done' || phase === 'failed' || phase === 'canceled';
}

export interface OfflineTaskErrorDto {
  /** 云端稳定错误码，客户端按码本地化。 */
  code: string;
  /** 云端给出的用户可读说明，未知码时展示。 */
  message?: string;
}

export interface OfflineFileDto {
  /** 任务内文件序号。 */
  idx: number;
  /** 任务内相对路径（`/` 分隔；展示前按不可信文本处理）。 */
  path: string;
  size: number;
  /** 已归档到云端存储，可取回。 */
  ready: boolean;
  /** 已取回到本机且本机任务仍在：对应的本机任务 id。 */
  localTaskId?: string | null;
}

export interface OfflineTaskDto {
  id: string;
  name: string;
  source: OfflineSourceDto;
  phase: OfflinePhase;
  /** 总字节数；取源前未知。 */
  bytesTotal?: number | null;
  bytesDone?: number;
  /** 命中云端缓存秒完成。 */
  cacheHit?: boolean;
  error?: OfflineTaskErrorDto | null;
  /** 文件清单：只有 `get` / `create` 带，列表为空。 */
  files?: OfflineFileDto[];
  /** 已取回到本机且本机任务仍在的文件数。 */
  fetchedFiles?: number;
  /** 云端已登记的文件数；大于 1 即多文件（BT 文件夹）任务。旧云端为 0。 */
  fileCount?: number;
  /** RFC 3339。 */
  createdAt: string;
  startedAt?: string | null;
  finishedAt?: string | null;
  /** 云端保留到期时间（完成 / 失败后才有）。 */
  expiresAt?: string | null;
  /** 云端最近一次刷新进度的时间（RFC 3339），用相邻两次的 bytesDone 估算速度；旧云端不发送。 */
  updatedAt?: string | null;
  /** 已开始的取源次数（含正在进行的这次）；大于 1 = 之前失败过，`error` 为上次失败原因。 */
  attempts?: number;
  /** 排队等待重试的时刻（RFC 3339），只在 `queued` 的失败退避期出现。 */
  retryAt?: string | null;
  /** 视频 + 音频分轨任务：0 号文件为视频、1 号为音频，一起取回时本机合成一个文件。 */
  trackPair?: boolean;
}

/** `agent.offline.quota`；未登录时 `signedIn=false`。 */
export interface OfflineQuotaDto {
  signedIn: boolean;
  /** 当前套餐开通了离线下载。 */
  enabled?: boolean;
  quotaBytes?: number;
  /** 已占用：未失败、未取消任务的文件体积之和。 */
  usedBytes?: number;
  /** 完成后在云端保留的天数。 */
  retentionDays?: number;
  /** 同时进行（排队 + 处理中）的任务数上限。 */
  maxConcurrent?: number;
  /** 每月取回额度（UTC+08:00 自然月）；0 = 当前套餐不能取回。 */
  deliveryMonthlyBytes?: number;
  /** 本月已取回：每个文件当月第一次取回时按体积计一次；跨过额度的那个文件照常给，可能超过额度。 */
  deliveryUsedBytes?: number;
  /** 下一次月额度重置时刻（RFC 3339）；旧版云端不提供每月取回额度时缺省。 */
  deliveryResetsAt?: string;
}

export interface OfflineListParams {
  /** 上一页的 `nextCursor`；缺省为第一页。 */
  cursor?: string | null;
  /** 页大小（1–100，缺省 20）。 */
  limit?: number | null;
}

/** `agent.offline.list`：最近创建在前。 */
export interface OfflineTaskPageDto {
  signedIn: boolean;
  items?: OfflineTaskDto[];
  nextCursor?: string | null;
}

export interface OfflineCreateParams {
  source: OfflineSourceDto;
  /** 自定义任务名；缺省由来源推导。 */
  name?: string | null;
  /** 取源请求上下文，只对 `http` 来源有效；agent 规范化后加密交给云端，任务结束即删除。 */
  request?: OfflineHttpRequestDto | null;
  /** 外部捕获事务 id，只对 `http` 来源有效：agent 以捕获原请求为底合并 `request` 并结束该事务。 */
  captureId?: string | null;
}

/** 取源请求上下文；语义同新建下载同名字段（请求头里的 Cookie / Referer / User-Agent 优先）。 */
export interface OfflineHttpRequestDto {
  userAgent?: string;
  referrer?: string;
  cookies?: string;
  headers?: Record<string, string>;
  httpUser?: string;
  httpPassword?: string;
}

export interface OfflineCreateResultDto {
  task: OfflineTaskDto;
  /** `false` = 同一来源已有未结束或未过期的任务，直接返回了它。 */
  created: boolean;
}

/** `agent.offline.get` / `agent.offline.delete` 参数。 */
export interface OfflineTaskIdParams {
  taskId: string;
}

export interface OfflineFetchParams {
  taskId: string;
  /** 要取回的文件序号；空 = 全部可取回文件。 */
  files?: number[];
  /** 保存目录（宿主上的绝对路径）；缺省 = 下载设置的默认目录。 */
  saveDir?: string | null;
}

export interface OfflineFetchResultDto {
  /** 本次新建的本机任务 id。 */
  taskIds: string[];
  /** 已取回过、本机任务仍在而跳过的文件数。 */
  existing?: number;
  /** 本次没能建任务的文件数。 */
  failed?: number;
  /** 第一个失败文件的原因（`failed > 0` 时）。 */
  failure?: ErrorReason | null;
}
