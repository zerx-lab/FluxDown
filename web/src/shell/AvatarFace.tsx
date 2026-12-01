// 圆形头像底座：有 `url` 时在首字母兜底之上叠一张 cover 裁切的图片；
// 加载中 / 加载失败 / 无地址一律显示 `children`（首字母），不会出现裂图。

import { useState } from 'react'
import type { ReactNode } from 'react'
import { cn } from '../lib/cn'

type Status = { url: string; status: 'loaded' | 'failed' }

export function AvatarFace({ url, name, className, children }: { url: string | null; name: string; className?: string; children: ReactNode }) {
  const [state, setState] = useState<Status | null>(null)
  // 地址变了（换头像）自动回到「加载中」，无需手动复位。
  const status = state?.url === url ? state.status : 'loading'
  return (
    <span className={cn('relative flex items-center justify-center overflow-hidden rounded-full', className)}>
      {status === 'loaded' ? null : children}
      {url !== null && status !== 'failed' ? (
        <img
          src={url}
          alt={name}
          referrerPolicy="no-referrer"
          draggable={false}
          className={cn('absolute inset-0 size-full rounded-full object-cover', status === 'loaded' ? null : 'opacity-0')}
          onLoad={() => setState({ url, status: 'loaded' })}
          onError={() => setState({ url, status: 'failed' })}
        />
      ) : null}
    </span>
  )
}
