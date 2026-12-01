// 活动栏账户头像的展示数据：来自主机（agent）快照的会话，与 GPUI `rail.rs::identity` 同规则。

import { useAgent } from '../lib/rpc'
import type { AgentSessionDto } from '../lib/rpc'
import { badgeText, parseBadgeColor } from '../pages/settings/sections/account/planBadgeText'

export interface AccountAvatarState {
  /** 悬浮提示 / 无障碍标签：展示名（· 完整徽标文字）；未登录为 null。 */
  label: string | null
  initial: string | null
  badgeColor: string | null
  /** 自定义头像地址；无头像 / 地址不是 http(s) 时为 null（回退首字母）。 */
  imageUrl: string | null
  /** 头像 `<img>` 的 alt：展示名；未登录为 null。 */
  name: string | null
}

/** 只放行 http(s) 绝对地址：头像 URL 来自云端，不让 `javascript:` / `data:` 等进入 `<img src>`。 */
export function avatarImageUrl(url: string | null | undefined): string | null {
  const trimmed = url?.trim()
  return trimmed && /^https?:\/\//i.test(trimmed) ? trimmed : null
}

export function accountAvatarOf(session: AgentSessionDto | null): AccountAvatarState {
  if (!session) return { label: null, initial: null, badgeColor: null, imageUrl: null, name: null }
  const nickname = session.user.nickname.trim()
  const name = nickname || (session.user.email.split('@')[0] ?? session.user.email)
  const plan = session.currentPlan
  const text = plan ? badgeText(plan, session.user.membershipOrdinal) : null
  const badgeColor = plan && text ? (parseBadgeColor(plan.badgeColor) ?? 'var(--fx-colors-accent-foreground, currentColor)') : null
  return {
    label: text ? `${name} · ${text}` : name,
    initial: [...name.trim()][0]?.toUpperCase() ?? null,
    badgeColor,
    imageUrl: avatarImageUrl(session.user.avatarUrl),
    name,
  }
}

export function useAccountAvatar(): AccountAvatarState {
  const session = useAgent((snapshot) => snapshot.session, null)
  return accountAvatarOf(session)
}
