// 头像裁剪对话框：显示已摆正的图片，拖动平移、滚轮 / 滑块缩放 1–4×，圆形遮罩即最终头像；
// 确认后把 `AvatarCrop`（摆正源图的归一化坐标，计算见 avatarCrop.ts）交给调用方上传。

import { useEffect, useLayoutEffect, useRef, useState } from 'react'
import type { PointerEvent } from 'react'
import { useT } from '../../../../i18n'
import type { AvatarCrop } from '../../../../lib/rpc'
import { ConfirmFooter, Dialog } from '../../../../ui'
import { clampZoom, cropZoom, initialCrop, panCrop, viewTransform, wheelZoom, zoomCrop } from './avatarCrop'
import type { Focus } from './avatarCrop'
import type { AvatarPreview } from './avatarPreview'

export function AvatarCropDialog({ preview: image, busy, onCancel, onConfirm }: { preview: AvatarPreview; busy: boolean; onCancel: () => void; onConfirm: (crop: AvatarCrop) => void }) {
  const t = useT()
  const [crop, setCrop] = useState(() => initialCrop(image))
  const [viewport, setViewport] = useState(0)
  // Radix Dialog 的 Portal 首帧不挂载子树，挂载时的 effect 拿不到节点；用回调 ref 存节点，节点出现后再测量 / 绑监听。
  const [element, setElement] = useState<HTMLDivElement | null>(null)
  const drag = useRef<{ id: number; x: number; y: number } | null>(null)
  const zoom = cropZoom(crop)

  useLayoutEffect(() => {
    if (!element) return
    const measure = () => setViewport(element.clientWidth)
    measure()
    const observer = new ResizeObserver(measure)
    observer.observe(element)
    return () => observer.disconnect()
  }, [element])

  // 滚轮事件在 React 里是被动监听，无法 preventDefault（会连带滚动对话框）；改用原生非被动监听。
  useEffect(() => {
    if (!element || busy) return
    const onWheel = (event: WheelEvent) => {
      event.preventDefault()
      const rect = element.getBoundingClientRect()
      const focus: Focus = { x: (event.clientX - rect.left) / rect.width, y: (event.clientY - rect.top) / rect.height }
      setCrop((current) => zoomCrop(current, image, wheelZoom(cropZoom(current), event.deltaY), focus))
    }
    element.addEventListener('wheel', onWheel, { passive: false })
    return () => element.removeEventListener('wheel', onWheel)
  }, [element, image, busy])

  const onPointerDown = (event: PointerEvent<HTMLDivElement>) => {
    if (busy || drag.current || (event.pointerType === 'mouse' && event.button !== 0)) return
    event.currentTarget.setPointerCapture(event.pointerId)
    drag.current = { id: event.pointerId, x: event.clientX, y: event.clientY }
  }
  const onPointerMove = (event: PointerEvent<HTMLDivElement>) => {
    const last = drag.current
    if (!last || last.id !== event.pointerId || viewport === 0) return
    const dx = event.clientX - last.x
    const dy = event.clientY - last.y
    drag.current = { id: last.id, x: event.clientX, y: event.clientY }
    setCrop((current) => panCrop(current, image, viewport, dx, dy))
  }
  const endDrag = (event: PointerEvent<HTMLDivElement>) => {
    if (drag.current?.id === event.pointerId) drag.current = null
  }

  const transform = viewport > 0 ? viewTransform(crop, image, viewport) : null

  return (
    <Dialog
      open
      onOpenChange={(open) => !open && !busy && onCancel()}
      title={t('accountAvatarCropTitle')}
      description={t('accountAvatarCropHint')}
      size="sm"
      modalLocked={busy}
      footer={<ConfirmFooter okLabel={t('accountAvatarCropConfirm')} cancelLabel={busy ? null : t('cancel')} onCancel={onCancel} onOk={() => onConfirm(crop)} okDisabled={transform === null} loading={busy} />}
    >
      <div className="flex flex-col items-center gap-3">
        <div
          ref={setElement}
          className="relative aspect-square w-full max-w-[300px] cursor-grab touch-none select-none overflow-hidden rounded-md bg-muted active:cursor-grabbing"
          onPointerDown={onPointerDown}
          onPointerMove={onPointerMove}
          onPointerUp={endDrag}
          onPointerCancel={endDrag}
        >
          {transform ? (
            <img
              src={image.url}
              alt=""
              draggable={false}
              width={image.width}
              height={image.height}
              className="pointer-events-none absolute top-0 left-0 max-w-none origin-top-left"
              style={{ width: image.width, height: image.height, transform: `translate(${transform.x}px, ${transform.y}px) scale(${transform.scale})` }}
            />
          ) : null}
          <div className="pointer-events-none absolute inset-0 rounded-full shadow-[0_0_0_9999px_rgb(0_0_0/0.5)] ring-1 ring-white/70" />
        </div>
        <input
          type="range"
          min={1}
          max={4}
          step={0.01}
          value={zoom}
          disabled={busy}
          aria-label={t('accountAvatarCropZoom')}
          className="w-full max-w-[300px] accent-accent-text"
          onChange={(event) => setCrop((current) => zoomCrop(current, image, clampZoom(event.target.valueAsNumber)))}
        />
      </div>
    </Dialog>
  )
}
