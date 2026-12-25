import { useEffect, useState } from 'react'

/** 每 `intervalMs` 刷新一次的当前时间戳（ms）；`null` = 不需要走字（不启动定时器）。 */
export function useNow(intervalMs: number | null = 1000): number {
  const [now, setNow] = useState(() => Date.now())
  useEffect(() => {
    if (intervalMs === null) return
    const timer = setInterval(() => setNow(Date.now()), intervalMs)
    return () => clearInterval(timer)
  }, [intervalMs])
  return now
}
