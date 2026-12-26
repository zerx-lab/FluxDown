/** 粒子猫各模块共用的插值函数;不依赖 DOM,可在测试与烘焙脚本里直接使用。 */

export const clamp = (value: number, low: number, high: number) => Math.min(high, Math.max(low, value));

export const smoothstep = (a: number, b: number, value: number) => {
  const t = clamp((value - a) / (b - a), 0, 1);
  return t * t * (3 - 2 * t);
};

/** 与帧率无关的指数趋近:`rate` 越大越快 */
export const damp = (from: number, to: number, rate: number, dt: number) => from + (to - from) * (1 - Math.exp(-rate * dt));

/** 把角度收进 ±π */
export const wrap = (angle: number) => angle - Math.PI * 2 * Math.round(angle / (Math.PI * 2));
