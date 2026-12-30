// 依赖浏览器全局，单独成文件：`downloadGuidance.ts` 经 RSS 展示逻辑被移动端转出，不能引用 DOM。
import { sampleDelay } from './downloadGuidance'

/** Timers can be suspended while the tab or device sleeps. Re-read wall time on return. */
export function watchSampleExpiry(received: number, expire: () => void, page: EventTarget = document, viewport: EventTarget = window) {
  let timer: ReturnType<typeof setTimeout>
  const stop = () => {
    clearTimeout(timer)
    page.removeEventListener('visibilitychange', check)
    viewport.removeEventListener('pageshow', check)
    viewport.removeEventListener('focus', check)
  }
  const check = () => {
    clearTimeout(timer)
    const delay = sampleDelay(received, Date.now())
    if (delay) timer = setTimeout(check, delay)
    else {
      stop()
      expire()
    }
  }
  page.addEventListener('visibilitychange', check)
  viewport.addEventListener('pageshow', check)
  viewport.addEventListener('focus', check)
  check()
  return stop
}
