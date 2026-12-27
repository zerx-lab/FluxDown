/**
 * 引导画面里的两处「景」与漂浮的光尘,都是粒子:
 * - 左:近五周的提交日历立成一片楼群,一天一栋,高度取真实提交数(没有数据时只有地块);
 * - 右:一间亮着灯、开着门的小屋,烟囱冒烟。
 * 这里只产出模型坐标(y 向上,+z 朝访客),飞散、汇聚与明暗在着色器里完成。
 */

/** 每颗粒子:位置 3 · 法线 3 · 色调 · 出场次序(0..1)· 归属(0 楼群 / 1 小屋 / 2 光尘) */
export const SCENERY_FLOATS = 9;

/** `tone` 在 0..1 之间是冷色由暗到亮,以下是另外几种材质 */
export const TONE = { warm: 2, smoke: 3 } as const;

const WEEKS = 5;
const WEEKDAYS = 7;
const CELLS = WEEKS * WEEKDAYS;
export const CITY_PARTICLES = 9000;
const HOUSE_PARTICLES = 5200;
const SMOKE_PARTICLES = 90;
const DUST_PARTICLES = 1700;
export const SCENERY_PARTICLES = CITY_PARTICLES + HOUSE_PARTICLES + SMOKE_PARTICLES + DUST_PARTICLES;

type Vec = readonly [number, number, number];

/** 往定长缓冲里写粒子;写满即止,没写满的部分归零(不可见)。 */
class Writer {
  private at: number;
  private readonly end: number;

  constructor(
    private readonly out: Float32Array,
    first: number,
    count: number,
    private readonly group: number,
  ) {
    this.at = first * SCENERY_FLOATS;
    this.end = this.at + count * SCENERY_FLOATS;
  }

  put(at: Vec, normal: Vec, tone: number, order: number): void {
    if (this.at >= this.end) return;
    this.out.set([...at, ...normal, tone, order, this.group], this.at);
    this.at += SCENERY_FLOATS;
  }

  /** 剩余粒子藏到不可见的退化位置(法线为零)。 */
  finish(): void {
    while (this.at < this.end) this.put([0, 0, 0], [0, 0, 0], 0, 1);
  }
}

interface Face {
  origin: Vec;
  u: Vec;
  v: Vec;
  normal: Vec;
  tone: number;
  /** 棱线色调;粒子沿棱加密,体块才有清楚的轮廓 */
  edge: number;
  /** 按面积分配粒子时的权重倍数 */
  weight?: number;
  /** 不落粒子的区域(u、v 坐标) */
  skip?: (u: number, v: number) => boolean;
  order?: number;
}

const along = (face: Face, u: number, v: number): Vec => [
  face.origin[0] + face.u[0] * u + face.v[0] * v,
  face.origin[1] + face.u[1] * u + face.v[1] * v,
  face.origin[2] + face.u[2] * u + face.v[2] * v,
];

/** R2 低差异序列:比随机点均匀,又没有网格感 */
function scatter(writer: Writer, face: Face, count: number, order: (y: number) => number): void {
  const edges = Math.round(count * 0.36);
  for (let i = 0; i < count; i++) {
    let u = (0.5 + (i + 1) * 0.7548776662466927) % 1;
    let v = (0.5 + (i + 1) * 0.5698402909980532) % 1;
    const onEdge = i < edges;
    if (onEdge) {
      const lengthU = Math.hypot(...face.u);
      const lengthV = Math.hypot(...face.v);
      const side = i % 2;
      if (v * (lengthU + lengthV) < lengthU) v = side;
      else {
        v = u;
        u = side;
      }
    }
    if (face.skip?.(u, v)) continue;
    const at = along(face, u, v);
    writer.put(at, face.normal, onEdge ? face.edge : face.tone, face.order ?? order(at[1]));
  }
}

function fill(writer: Writer, faces: readonly Face[], count: number, order: (y: number) => number): void {
  const areas = faces.map((face) => Math.hypot(...face.u) * Math.hypot(...face.v) * (face.weight ?? 1));
  const total = areas.reduce((sum, area) => sum + area, 0);
  faces.forEach((face, i) => scatter(writer, face, Math.floor((areas[i] / total) * count), order));
  writer.finish();
}

/** 看得见的三面加左侧:底面永远朝下,不画 */
function box(low: Vec, high: Vec, tone: number, edge: number, order?: number): Face[] {
  const [w, h, d] = [high[0] - low[0], high[1] - low[1], high[2] - low[2]];
  const share = { tone, edge, order };
  return [
    { origin: [low[0], high[1], low[2]], u: [w, 0, 0], v: [0, 0, d], normal: [0, 1, 0], ...share, tone: edge, weight: 1.6 },
    { origin: [low[0], low[1], high[2]], u: [w, 0, 0], v: [0, h, 0], normal: [0, 0, 1], ...share },
    { origin: [high[0], low[1], low[2]], u: [0, 0, d], v: [0, h, 0], normal: [1, 0, 0], ...share },
    { origin: low, u: [0, 0, d], v: [0, h, 0], normal: [-1, 0, 0], ...share },
  ];
}

export interface Day {
  /** YYYY-MM-DD */
  date: string;
  commits: number;
}

/** 写入楼群。`days` 按日期升序;最近一周在最前排,同一列是同一个星期几。 */
export function writeCity(out: Float32Array, days: readonly Day[]): void {
  const heights = new Float32Array(CELLS);
  const last = days.at(-1);
  if (last) {
    const peak = Math.max(1, ...days.map((day) => day.commits));
    // 最近一天落在最前排它自己的星期几上,往前依次倒推
    const newest = (WEEKS - 1) * WEEKDAYS + new Date(`${last.date}T00:00:00Z`).getUTCDay();
    days.forEach((day, i) => {
      const cell = newest - (days.length - 1 - i);
      if (cell >= 0 && day.commits > 0) heights[cell] = 0.1 + 0.95 * Math.sqrt(day.commits / peak);
    });
  }
  const pitch = 0.29;
  const half = 0.098;
  const faces: Face[] = [];
  heights.forEach((height, cell) => {
    const x = ((cell % WEEKDAYS) - (WEEKDAYS - 1) / 2) * pitch;
    const z = (Math.floor(cell / WEEKDAYS) - (WEEKS - 1) / 2) * pitch;
    const tone = 0.1 + 0.5 * height;
    faces.push(...box([x - half, 0, z - half], [x + half, Math.max(0.025, height), z + half], tone, Math.min(1, tone + 0.45), cell / CELLS));
  });
  const writer = new Writer(out, 0, CITY_PARTICLES, 0);
  fill(writer, faces, CITY_PARTICLES, () => 0);
}

const HOUSE = { half: 0.56, depth: 0.46, wall: 0.62, ridge: 1.14 } as const;
/** 门口:流光汇到这里 */
export const DOOR: Vec = [-0.22, 0.2, HOUSE.depth];
export const CHIMNEY: Vec = [0.3, 1.2, -0.12];

function writeHouse(out: Float32Array): void {
  const { half, depth, wall, ridge } = HOUSE;
  const width = half * 2;
  // 门与窗在正面上的范围(模型坐标)
  const door = (x: number, y: number) => x > -0.36 && x < -0.08 && y < 0.44;
  const glass = (x: number, y: number) => x > 0.12 && x < 0.42 && y > 0.22 && y < 0.48;
  const attic = (x: number, y: number) => Math.hypot(x, y - 0.8) < 0.09;
  const slope = Math.hypot(half, ridge - wall);
  const roofNormal: Vec = [(ridge - wall) / slope, half / slope, 0];
  const eave = 1.14;
  const overhang = 0.08;
  const roofDepth = (depth + overhang) * 2;
  const roof = (side: number): Face => ({
    origin: [0, ridge + 0.02, -depth - overhang],
    u: [0, 0, roofDepth],
    v: [side * half * eave, (wall - ridge) * eave, 0],
    normal: [side * roofNormal[0], roofNormal[1], 0],
    tone: 0.34,
    edge: 0.95,
    weight: 1.25,
  });
  const faces: Face[] = [
    // 正面山墙:三角以外、门窗之内都不落粒子
    {
      origin: [-half, 0, depth],
      u: [width, 0, 0],
      v: [0, ridge, 0],
      normal: [0, 0, 1],
      tone: 0.2,
      edge: 0.6,
      skip: (u, v) => {
        const x = -half + u * width;
        const y = v * ridge;
        return y > wall + (ridge - wall) * (1 - Math.abs(x) / half) || door(x, y) || glass(x, y) || attic(x, y);
      },
    },
    { origin: [half, 0, -depth], u: [0, 0, depth * 2], v: [0, wall, 0], normal: [1, 0, 0], tone: 0.14, edge: 0.6 },
    { origin: [-half, 0, -depth], u: [0, 0, depth * 2], v: [0, wall, 0], normal: [-1, 0, 0], tone: 0.14, edge: 0.6 },
    roof(1),
    roof(-1),
    ...box([CHIMNEY[0] - 0.07, 0.86, CHIMNEY[2] - 0.07], [CHIMNEY[0] + 0.07, CHIMNEY[1], CHIMNEY[2] + 0.07], 0.3, 0.9),
    // 灯光:门、窗(留出窗棂)、阁楼圆窗,以及门口洒在地上的一片
    { origin: [-0.36, 0, depth], u: [0.28, 0, 0], v: [0, 0.44, 0], normal: [0, 0, 1], tone: TONE.warm, edge: TONE.warm, weight: 3, order: 0.8 },
    {
      origin: [0.12, 0.22, depth],
      u: [0.3, 0, 0],
      v: [0, 0.26, 0],
      normal: [0, 0, 1],
      tone: TONE.warm,
      edge: TONE.warm,
      weight: 3,
      order: 0.86,
      skip: (u, v) => Math.abs(u - 0.5) < 0.05 || Math.abs(v - 0.5) < 0.055,
    },
    {
      origin: [-0.08, 0.72, depth],
      u: [0.16, 0, 0],
      v: [0, 0.16, 0],
      normal: [0, 0, 1],
      tone: TONE.warm,
      edge: TONE.warm,
      weight: 3,
      order: 0.92,
      skip: (u, v) => Math.hypot(u - 0.5, v - 0.5) > 0.46,
    },
    {
      origin: [-0.66, 0, depth],
      u: [0.88, 0, 0],
      v: [0, 0, 0.62],
      normal: [0, 1, 0],
      tone: TONE.warm,
      edge: TONE.warm,
      weight: 0.7,
      order: 1,
      // 越远越宽、越稀的梯形
      skip: (u, v) => Math.abs(u - 0.5) > 0.17 + 0.33 * v || (u * 97.3 + v * 57.7) % 1 < v * 0.85,
    },
  ];
  fill(new Writer(out, CITY_PARTICLES, HOUSE_PARTICLES, 1), faces, HOUSE_PARTICLES, (y) => Math.min(1, y / 1.3) * 0.8);
}

export function createScenery(days: readonly Day[]): Float32Array<ArrayBuffer> {
  const out = new Float32Array(SCENERY_PARTICLES * SCENERY_FLOATS);
  writeCity(out, days);
  writeHouse(out);
  const smoke = new Writer(out, CITY_PARTICLES + HOUSE_PARTICLES, SMOKE_PARTICLES, 1);
  for (let i = 0; i < SMOKE_PARTICLES; i++) smoke.put(CHIMNEY, [0, 1, 0], TONE.smoke, 1);
  const dust = new Writer(out, CITY_PARTICLES + HOUSE_PARTICLES + SMOKE_PARTICLES, DUST_PARTICLES, 2);
  for (let i = 0; i < DUST_PARTICLES; i++) dust.put([0, 0, 0], [0, 0, 1], 0, i / DUST_PARTICLES);
  return out;
}
