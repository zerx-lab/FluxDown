import { useCallback, useEffect, useLayoutEffect, useRef, useState, type KeyboardEvent, type PointerEvent } from "react";
import Dialog from "@/components/pay/Dialog";
import type { AccountMessages } from "@/i18n/messages/account";
import {
  CROP_MAX_ZOOM, CROP_MIN_ZOOM, cropRegion, cropScale, initialCropView, panCropView, resizeCropView, zoomCropView,
  type AvatarCropRegion, type CropView,
} from "@/lib/account/avatar";
import { Spinner } from "./ui";

type ProfileMessages = AccountMessages["security"]["profile"];

interface ViewState {
  /** 视口边长(CSS 像素);`view` 的偏移以它为单位。 */
  viewport: number;
  view: CropView;
}

const KEY_STEP = 16;
const WHEEL_ZOOM_RATE = 0.0015;
const LINE_HEIGHT = 16;

function CropBody({
  file,
  p,
  onCancel,
  onInvalid,
  onConfirm,
}: {
  file: File;
  p: ProfileMessages;
  onCancel: () => void;
  onInvalid: () => void;
  onConfirm: (region: AvatarCropRegion) => void;
}) {
  const frame = useRef<HTMLDivElement>(null);
  const drag = useRef<{ id: number; x: number; y: number } | null>(null);
  const [url, setUrl] = useState<string | null>(null);
  const [size, setSize] = useState<{ w: number; h: number } | null>(null);
  const [viewport, setViewport] = useState(0);
  const [state, setState] = useState<ViewState | null>(null);

  useEffect(() => {
    const objectUrl = URL.createObjectURL(file);
    setUrl(objectUrl);
    return () => URL.revokeObjectURL(objectUrl);
  }, [file]);

  useLayoutEffect(() => {
    const el = frame.current;
    if (!el) return;
    const observer = new ResizeObserver(([entry]) => {
      if (entry) setViewport(Math.round(entry.contentRect.width));
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, []);

  // 首次得到图片尺寸与视口 → 1× 居中;之后视口变化只按比例换算偏移。
  useEffect(() => {
    if (!size || viewport <= 0) return;
    setState((prev) => {
      if (!prev) return { viewport, view: initialCropView(viewport, size.w, size.h) };
      if (prev.viewport === viewport) return prev;
      return { viewport, view: resizeCropView(prev.view, prev.viewport, viewport, size.w, size.h) };
    });
  }, [size, viewport]);

  const update = useCallback((fn: (view: CropView, viewport: number) => CropView) => {
    setState((prev) => (prev ? { viewport: prev.viewport, view: fn(prev.view, prev.viewport) } : prev));
  }, []);

  // 滚轮缩放要 preventDefault(阻止页面滚动),必须是非 passive 监听,React 的 onWheel 做不到。
  useEffect(() => {
    const el = frame.current;
    if (!el || !size) return;
    const onWheel = (e: WheelEvent) => {
      e.preventDefault();
      const rect = el.getBoundingClientRect();
      const delta = e.deltaMode === 1 ? e.deltaY * LINE_HEIGHT : e.deltaY;
      const focus = { x: e.clientX - rect.left, y: e.clientY - rect.top };
      update((view, v) => zoomCropView(view, view.zoom * Math.exp(-delta * WHEEL_ZOOM_RATE), v, size.w, size.h, focus));
    };
    el.addEventListener("wheel", onWheel, { passive: false });
    return () => el.removeEventListener("wheel", onWheel);
  }, [size, update]);

  function pointerDown(e: PointerEvent<HTMLDivElement>) {
    if (!state || e.button !== 0) return;
    e.currentTarget.setPointerCapture(e.pointerId);
    drag.current = { id: e.pointerId, x: e.clientX, y: e.clientY };
  }

  function pointerMove(e: PointerEvent<HTMLDivElement>) {
    const d = drag.current;
    if (!d || d.id !== e.pointerId || !size) return;
    const dx = e.clientX - d.x;
    const dy = e.clientY - d.y;
    d.x = e.clientX;
    d.y = e.clientY;
    update((view, v) => panCropView(view, dx, dy, v, size.w, size.h));
  }

  function pointerEnd(e: PointerEvent<HTMLDivElement>) {
    if (drag.current?.id === e.pointerId) drag.current = null;
  }

  function keyDown(e: KeyboardEvent<HTMLDivElement>) {
    if (!size) return;
    const step = { ArrowLeft: [KEY_STEP, 0], ArrowRight: [-KEY_STEP, 0], ArrowUp: [0, KEY_STEP], ArrowDown: [0, -KEY_STEP] }[e.key];
    if (!step) return;
    e.preventDefault();
    update((view, v) => panCropView(view, step[0] ?? 0, step[1] ?? 0, v, size.w, size.h));
  }

  const scale = state && size ? cropScale(state.viewport, size.w, size.h, state.view.zoom) : 0;

  return (
    <>
      <p className="text-[13px] leading-relaxed text-muted">{p.avatarCropHint}</p>
      <div
        ref={frame}
        role="group"
        aria-label={p.avatarCropTitle}
        tabIndex={0}
        onPointerDown={pointerDown}
        onPointerMove={pointerMove}
        onPointerUp={pointerEnd}
        onPointerCancel={pointerEnd}
        onKeyDown={keyDown}
        className="relative mx-auto mt-4 aspect-square w-full max-w-[300px] cursor-grab touch-none select-none overflow-hidden rounded-lg bg-inset active:cursor-grabbing"
      >
        {!state && (
          <span className="absolute inset-0 grid place-items-center text-muted">
            <Spinner size={18} />
          </span>
        )}
        {url && (
          <img
            src={url}
            alt=""
            draggable={false}
            onLoad={(e) => {
              const { naturalWidth: w, naturalHeight: h } = e.currentTarget;
              if (w > 0 && h > 0) setSize({ w, h });
              else onInvalid();
            }}
            onError={onInvalid}
            className={`pointer-events-none absolute left-0 top-0 max-w-none ${state ? "" : "opacity-0"}`}
            style={
              state && size
                ? { width: size.w * scale, height: size.h * scale, transform: `translate(${state.view.ox}px, ${state.view.oy}px)` }
                : undefined
            }
          />
        )}
        <div className="pointer-events-none absolute inset-0 rounded-full shadow-[0_0_0_999px_rgb(0_0_0/0.55)] ring-1 ring-white/70" />
      </div>
      <input
        type="range"
        min={CROP_MIN_ZOOM}
        max={CROP_MAX_ZOOM}
        step={0.01}
        value={state?.view.zoom ?? CROP_MIN_ZOOM}
        disabled={!state}
        aria-label={p.avatarCropZoom}
        onChange={(e) => {
          if (!size) return;
          const zoom = e.currentTarget.valueAsNumber;
          update((view, v) => zoomCropView(view, zoom, v, size.w, size.h));
        }}
        className="mx-auto mt-4 block w-full max-w-[300px] accent-[var(--accent)] disabled:opacity-50"
      />
      <div className="mt-6 grid grid-cols-2 gap-3">
        <button type="button" onClick={onCancel} className="btn btn-secondary">
          {p.avatarCropCancel}
        </button>
        <button
          type="button"
          disabled={!state || !size}
          onClick={() => {
            if (state && size) onConfirm(cropRegion(state.view, state.viewport, size.w, size.h));
          }}
          className="btn btn-primary disabled:opacity-60"
        >
          {p.avatarCropConfirm}
        </button>
      </div>
    </>
  );
}

/**
 * 头像裁剪对话框:`file` 非空即打开;拖动 / 滚轮 / 滑块(1–4×)选择区域,圆形遮罩示意最终头像。
 * 内容只在打开时挂载,所以每次选图都从 1× 居中重新开始。
 */
export default function AvatarCropDialog({
  file,
  p,
  onCancel,
  onInvalid,
  onConfirm,
}: {
  file: File | null;
  p: ProfileMessages;
  onCancel: () => void;
  /** 图片无法显示(解码失败 / 尺寸为 0)。 */
  onInvalid: () => void;
  onConfirm: (region: AvatarCropRegion) => void;
}) {
  return (
    <Dialog open={file != null} onClose={onCancel} title={p.avatarCropTitle} closeLabel={p.avatarCropClose}>
      {file && <CropBody file={file} p={p} onCancel={onCancel} onInvalid={onInvalid} onConfirm={onConfirm} />}
    </Dialog>
  );
}
