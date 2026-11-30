// FluxCloud 主题市场（native/protocol/src/cloud_theme.rs，`agent.cloudTheme.*`）。

/** 已上架主题（取最新一次通过审核的修订）；`id` 由云端分配，与主题文件 `meta.id` 无关。 */
export interface CloudThemeDto {
  id: string;
  name: string;
  author: string;
  description?: string | null;
  tags?: string[];
  revision: number;
  version?: string | null;
  contentSha256: string;
  /** RFC 3339。 */
  updatedAt: string;
}

export interface CloudThemeListDto {
  themes: CloudThemeDto[];
}

export interface CloudThemeGetParams {
  themeId: string;
}

/** 已上架主题与其主题文件原文（JSON 对象文本）。 */
export interface CloudThemeContentDto {
  theme: CloudThemeDto;
  content: string;
}

/** GPUI v2 主题文件原文；同一作者同一 `meta.id` 再次分享 = 新修订（进入待审）。 */
export interface CloudThemeShareParams {
  content: string;
}

export type CloudThemeReviewStatus = 'pending' | 'approved' | 'rejected';

export interface CloudThemeSubmissionDto {
  themeId: string;
  revision: number;
  name: string;
  status: CloudThemeReviewStatus;
  reviewNote?: string | null;
  listed: boolean;
  createdAt: string;
  reviewedAt?: string | null;
}

/** 未登录时 `signedIn=false` 且 `submissions` 为空。 */
export interface CloudThemeMineDto {
  signedIn: boolean;
  submissions: CloudThemeSubmissionDto[];
}
