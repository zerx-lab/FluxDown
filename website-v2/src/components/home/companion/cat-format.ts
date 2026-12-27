/**
 * `cat.bin` 的布局:烘焙脚本(scripts/bake-cat-particles.ts)与运行时共用。
 *
 * 文件 = 头(Uint16 × 8)+ 粒子(每颗 `STRIDE` 字节,原样上传为顶点缓冲)+ 骨骼矩阵(Int16,每帧每根骨 3×4 行主序)。
 * 坐标与房间里的猫一致:头朝 +z,左边是 +x,站立时肩高约 0.35。
 */

/** 身体粒子数、五官粒子数、骨数、帧数、头骨序号(u16),头的转动支点(i16×3,定点,绑定姿势) */
export const HEADER = 8;
/** 位置 i16×3 · 法线 i8×3 · 骨 a/b u8×2 · 骨 a 权重 u8 · 白毛 u8 · 种类 u8 · 头部权重 u8 · 眼睛纵坐标 u8 */
export const STRIDE = 16;
/** 位置与矩阵的定点刻度:±2 个模型单位 */
export const FIXED = 16384;

export const KIND = { fur: 0, ear: 1, iris: 2, glint: 3, nose: 4, whisker: 5, pupil: 6 } as const;

/** 各动作在帧序列里的起点与帧数;多帧的是循环动作 */
export const CLIPS = {
  walk: [0, 20],
  run: [20, 14],
  sit: [34, 14],
  curl: [48, 1],
  crouch: [49, 1],
  leap: [50, 1],
  stretch: [51, 1],
} as const satisfies Record<string, readonly [start: number, frames: number]>;
export type ClipName = keyof typeof CLIPS;
export const FRAMES = 52;

/** 走、跑一个循环前进多少模型单位:步频由位移决定,脚底不打滑 */
export const STRIDE_LENGTH = { walk: 0.61, run: 1.03 } as const;
