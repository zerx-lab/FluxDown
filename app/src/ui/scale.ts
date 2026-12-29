// 速度曲线的纵轴刻度（纯函数）。

/** 每个 1024 倍之内可用的上限。 */
const STEPS = [1, 1.5, 2, 3, 4, 5, 6, 8, 10, 15, 20, 30, 40, 50, 60, 80, 100, 150, 200, 300, 400, 500, 600, 800, 1024];

/**
 * 纵轴上限（字节 / 秒）：不小于 `peak` 的整刻度，至少 1 KB/s。
 * 取整后上限很少变化，速度小幅波动时曲线不会跟着伸缩。
 */
export function axisMax(peak: number): number {
  let unit = 1024;
  while (peak > unit * 1024) unit *= 1024;
  return unit * (STEPS.find((step) => peak <= step * unit) ?? 1024);
}
