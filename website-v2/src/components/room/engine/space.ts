/**
 * 房间的尺寸、家具占位与机位。
 *
 * 1 单位 = 1 米;x 向右,y 向上,z 朝观众;后墙 z = -2.3,窗在左墙。
 * 数值与离线建模、烘焙用的 Blender 场景一致:改家具位置须重新烘焙,不能只改这里。
 */
import { Vector3 } from "three";

export const ROOM = { x: 2.6, z: 2.3, h: 2.75 } as const;
export const WINDOW = { x: -2.65, z0: -1.35, z1: 0.75, y0: 0.62, y1: 2.3 } as const;
export const DESK = { x: -0.75, z: -1.88, w: 1.9, d: 0.78, y: 0.736 } as const;
export const CHAIR = { x: -0.81, z: -1.16, seat: 0.475 } as const;
/** 主屏(微弧)与竖屏 */
export const MONITOR = { x: -0.83, y: 1.105, z: -2.02, w: 0.82, h: 0.36 } as const;
export const SIDE_SCREEN = { x: -0.12, y: 1.14, z: -1.95 } as const;
export const KEYBOARD = { x: -0.81, y: 0.768, z: -1.67 } as const;
/** 墙上的点阵屏 */
export const BOARD = { x: -0.73, y: 1.8, z: -2.262, w: 1.24, h: 0.32 } as const;
export const CLOCK = { x: 0.42, y: 2, z: -2.255, r: 0.145 } as const;
export const PC = { x: 0.47, y: 0.255, z: -1.713, w: 0.17, h: 0.4 } as const;
export const BASKET = { x: 0.08, z: -1.38, rx: 0.24, rz: 0.19, h: 0.135, turn: 0.5 } as const;
export const RUG = { x: 0.05, z: 0.55, w: 2.3, d: 1.7, y: 0.026 } as const;
/** 台灯灯罩里灯泡的真实位置,与它在桌面上照亮的地方 */
export const LAMP_HEAD = new Vector3(-1.448, 1.43, -2.105);
export const LAMP_POOL = new Vector3(-1.09, 0.745, -1.66);
/** 台灯的光源点:放在灯罩口外,烘焙与实时光照都从这里发出,避免被灯罩自己挡住 */
export const LAMP_BULB = new Vector3(-1.25, 1.345, -1.76);
export const LAMP_AIM = new Vector3(-1.09, 0.735, -1.66);
export const PENDANT = new Vector3(0.15, 1.97, 0.55);
/** 窗台上的花盆:中心、土面高度、土面半径 */
export const POT = { x: -2.428, z: -1.147, soil: 0.885, r: 0.118 } as const;
/** 灯带:桌面后缘 */
export const STRIP = { x: -0.75, y: 0.761, z: -2.28, w: 1.5 } as const;
/** 架子各层台面:[y, x 左, x 右, 层高] */
export const SHELVES: readonly (readonly [number, number, number, number])[] = [
  [0.518, 1.62, 2.5, 0.31],
  [0.854, 1.62, 2.5, 0.49],
  [1.369, 1.62, 2.5, 0.4],
  [1.8, 0.86, 2.46, 0.85],
];
export const SHELF_Z = -2.0;

/** 地面上走不过去、纸也落不下去的东西:[x0, x1, z0, z1] */
const BLOCKED: readonly (readonly [number, number, number, number])[] = [
  [-1.14, -0.48, -1.5, -0.84], // 椅子底座
  [-1.72, 0.22, -2.3, -1.86], // 桌下深处
  [0.34, 0.6, -2.3, -1.68], // 主机
  [0.68, 2.6, -2.3, -1.66], // 架子
  [-0.2, 0.36, -1.62, -1.12], // 纸篓
  [-2.6, -1.0, 0.5, 2.3], // 单椅
  [-0.95, 1.65, 1.66, 2.3], // 矮柜
];

/** 猫爱待的地方:[x, z]。离家具至少 0.24,椅子转到哪边都离他的脚至少 0.35,离地上的纸摞至少 0.3 */
export const HAUNTS: readonly (readonly [number, number])[] = [
  [-0.62, -0.12],
  [-1.5, -0.25],
  [-0.35, 0.35],
  [0.35, 0.1],
  [0.95, 0.75],
  [1.35, -0.35],
  [0.65, -0.9],
];

/** 猫找路时每帧要查上百次,所以不分配。 */
export function isFree(x: number, z: number, margin: number): boolean {
  if (Math.abs(x) > ROOM.x - 0.08 - margin || Math.abs(z) > ROOM.z - 0.08 - margin) return false;
  for (const box of BLOCKED) if (x >= box[0] - margin && x <= box[1] + margin && z >= box[2] - margin && z <= box[3] + margin) return false;
  return true;
}

/** 地面高度:地毯比地板高一点。 */
export const groundAt = (x: number, z: number): number => (Math.abs(x - RUG.x) < RUG.w / 2 + 0.12 && Math.abs(z - RUG.z) < RUG.d / 2 + 0.12 ? RUG.y : 0);

/** 0..1 的确定性散列:同一个编号在任何设备上落在同一处。 */
export function hash(n: number, salt = 0): number {
  let h = Math.imul(n ^ (salt * 0x9e3779b1), 0x85ebca6b);
  h = Math.imul(h ^ (h >>> 13), 0xc2b2ae35);
  return ((h ^ (h >>> 16)) >>> 0) / 4294967296;
}

export type SpotName = "room" | "him" | "seat" | "window" | "floor" | "shelf" | "board" | "wall" | "door" | "plant" | "cat";

export interface Spot {
  at: Vector3;
  look: Vector3;
  /** 垂直视角(度) */
  fov: number;
  /** 允许转头的范围(弧度):左右、上下 */
  yaw: number;
  pitch: number;
  /** 眼睛适应后的亮度倍数:走到暗处会慢慢看清 */
  gain: number;
}

const spot = (at: [number, number, number], look: [number, number, number], fov: number, yaw = 0.55, pitch = 0.32, gain = 1): Spot => ({ at: new Vector3(...at), look: new Vector3(...look), fov, yaw, pitch, gain });

/** 站位都在成年人眼高附近:画面始终是「站在屋里看」,没有俯视模型的机位。 */
export const SPOTS: Record<SpotName, Spot> = {
  // 侧面看他:脸、窗外、屏幕同框
  room: spot([1.5, 1.33, -0.42], [-0.95, 1.0, -1.22], 48, Math.PI, 0.6),
  // 他的正脸;实际位置随椅子朝向变(见 Person.portrait)
  him: spot([0, 1.24, -1.83], [-0.81, 1.2, -1.13], 34, 0.5, 0.3, 1.12),
  seat: spot([-0.79, 1.3, -1.13], [-0.74, 0.96, -1.95], 56, 0.7, 0.45),
  window: spot([-1.25, 1.46, -0.12], [-2.65, 1.45, -0.26], 50, 0.8, 0.4),
  floor: spot([0.95, 1.5, 0.95], [-0.05, 0.05, -0.62], 46, 0.7, 0.4, 1.15),
  shelf: spot([0.95, 1.32, 0.05], [1.68, 1.02, -2.05], 46, 0.55, 0.32, 1.9),
  board: spot([-0.5, 1.56, -0.62], [-0.73, 1.72, -2.28], 46),
  wall: spot([0.46, 1.42, -1.12], [0.46, 1.42, -2.28], 46, 0.55, 0.32, 1.6),
  door: spot([0.35, 1.44, -0.3], [0.5, 1.3, 2.3], 50, 0.9, 0.32, 2),
  // 盆偏左,右边留给伸过来的水壶
  plant: spot([-1.38, 1.4, -0.42], [-2.32, 1.02, -1.2], 44, 0.6, 0.35, 1.15),
  cat: spot([1.15, 0.72, 0.95], [0.4, 0.3, -0.2], 40, 0.6, 0.3, 1.2),
};
