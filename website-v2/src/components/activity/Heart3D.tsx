/**
 * 零依赖原生 WebGL 3D 可旋转液态金属/宝石爱心（灵感源自 super.engineering/sponsor）：
 * - 几何：基于圆润三次贝塞尔心形轮廓等弧长采样（128 点）× 30 层超椭圆（Le=3, At=0.46）无缝闭合网格，无折痕无竖缝
 * - 材质：解析工作室环境反射（亮穹顶 + 柔和地平线过渡带 + 地面反光 + Fresnel 轮廓光 + 双瓣高光），
 *   自动感知浅/深色主题（html[data-theme="dark"]），颜色随赞助金额平滑从樱粉 → 玫瑰粉紫 → 宝石红 → 鎏金演进
 * - 交互：鼠标/触屏 360° 拖拽旋转 + 惯性阻尼 + 弹簧回正 + 卡片内鼠标微倾跟随 + 点击戳动弹跳 + 金额变化高光脉冲
 */
import { useEffect, useRef, useState } from "react";

interface Props {
  amount: number;
  level: 0 | 1 | 2 | 3;
}

const VERT_SRC = `
attribute vec3 aPos;
attribute vec3 aNorm;

uniform mat4 uProj;
uniform mat4 uView;
uniform mat4 uModel;
uniform mat3 uNormalMat;
uniform float uScaleX;
uniform float uScaleY;

varying vec3 vNormal;
varying vec3 vView;

void main() {
  vec3 p = vec3(aPos.x * uScaleX, aPos.y * uScaleY, aPos.z);
  vec4 mv = uView * uModel * vec4(p, 1.0);
  vNormal = normalize(uNormalMat * aNorm);
  vView = -mv.xyz;
  gl_Position = uProj * mv;
}
`;

const FRAG_SRC = `
precision highp float;

uniform float uLove;
uniform float uPulse;
uniform float uDark;

varying vec3 vNormal;
varying vec3 vView;

vec3 hsl(float h, float s, float l) {
  vec3 k = mod(h / 30.0 + vec3(0.0, 8.0, 4.0), 12.0);
  float a = s * min(l, 1.0 - l);
  return l - a * clamp(min(k - 3.0, 9.0 - k), -1.0, 1.0);
}

// 工作室环境反射：亮穹顶 + 宽柔地平线暗带 + 地面回弹光，让曲面呈现浓郁饱满的彩色金属/宝石体积感
vec3 studioEnv(vec3 d, float hue, float sat) {
  vec3 glint = hsl(hue, sat * 0.25, mix(0.99, 0.96, uDark));
  vec3 light = hsl(hue, mix(0.28, 0.34, uDark) + sat * 0.48, mix(0.90, 0.82, uDark));
  vec3 mid   = hsl(hue, 0.38 + sat * 0.50, mix(0.68, 0.50, uDark));
  vec3 deep  = hsl(hue, 0.42 + sat * 0.48, mix(0.46, 0.24, uDark));
  vec3 shade = hsl(hue, 0.36 + sat * 0.44, mix(0.32, 0.13, uDark));

  vec3 sky = mix(mid, light, smoothstep(0.02, 0.62, d.y));
  sky = mix(sky, glint, smoothstep(0.58, 1.0, d.y));

  vec3 ground = mix(deep, shade, smoothstep(-0.05, -0.55, d.y));
  ground = mix(ground, light * 0.92, smoothstep(-0.95, -0.55, d.y) * mix(0.58, 0.48, uDark));

  vec3 c = mix(ground, sky, smoothstep(-0.34, 0.34, d.y));
  return c * (1.0 - mix(0.18, 0.28, uDark) * exp(-pow(d.y / 0.42, 2.0)));
}

void main() {
  vec3 N = normalize(vNormal);
  vec3 V = normalize(vView);
  vec3 R = reflect(-V, N);

  float t = clamp(uLove, 0.0, 1.0);
  // 樱粉紫(328°) -> 玫瑰粉(346°) -> 宝石绯红(362°) -> 暖金玫瑰(395°)
  float hue = 328.0 + smoothstep(0.0, 0.55, t) * 26.0 + smoothstep(0.55, 1.0, t) * 41.0;
  float sat = 0.46 + smoothstep(0.0, 0.85, t) * 0.44;

  vec3 col = studioEnv(R, hue, sat);

  // 内部透光底色（避免正面中心过白发灰，让心体内部始终饱满有色泽）
  float facing = max(dot(N, V), 0.0);
  vec3 coreTint = hsl(hue - 6.0, min(0.95, sat + 0.18), mix(0.62, 0.48, uDark));
  col = mix(col, coreTint, pow(facing, 1.8) * mix(0.24, 0.20, uDark));

  // Fresnel 彩色边缘光泽
  float fres = pow(1.0 - facing, 2.8);
  col += hsl(hue + 16.0, sat * 0.85, mix(0.95, 0.86, uDark)) * fres * 0.36;

  // 双瓣高光（锐利核心 + 柔和肩部）
  float key = max(dot(R, normalize(vec3(-0.38, 0.82, 0.55))), 0.0);
  float spec = pow(key, 44.0) * 0.78 + pow(key, 9.0) * 0.24;
  col += mix(vec3(1.0), hsl(hue + 24.0, sat * 0.8, 0.88), 0.55) * spec * (0.48 + uPulse * 0.9);

  gl_FragColor = vec4(clamp(col, 0.0, 1.0), 1.0);
}
`;

/** 将赞助金额（人民币）映射为 0..1 的连续 love 强度。 */
function amountToLove(amount: number): number {
  const thresholds = [1, 10, 20, 50, 100, 300, 1000];
  let idx = 0;
  for (let i = 0; i < thresholds.length - 1; i++) {
    if (amount >= thresholds[i]) idx = i;
  }
  const lo = thresholds[idx];
  const hi = thresholds[idx + 1] ?? lo;
  const frac = hi > lo ? Math.min(1, Math.max(0, (amount - lo) / (hi - lo))) : 1;
  return Math.min(1, Math.max(0.08, (idx + frac) / (thresholds.length - 1)));
}

/**
 * 纯数学等弧长采样圆润心形 4 段三次贝塞尔路径：
 * M 100 177
 * C 93 172, 20 121, 20 66
 * C 20 33, 44 12, 70 12
 * C 85 12, 96 20, 100 31
 * C 104 20, 115 12, 130 12
 * C 156 12, 180 33, 180 66
 * C 180 121, 107 172, 100 177
 */
function sampleHeartOutline(count = 128): [number, number][] {
  type Cubic = [number, number, number, number, number, number, number, number];
  const segs: Cubic[] = [
    [100, 177, 93, 172, 20, 121, 20, 66],
    [20, 66, 20, 33, 44, 12, 70, 12],
    [70, 12, 85, 12, 96, 20, 100, 31],
    [100, 31, 104, 20, 115, 12, 130, 12],
    [130, 12, 156, 12, 180, 33, 180, 66],
    [180, 66, 180, 121, 107, 172, 100, 177],
  ];

  // 高密度折线近似弧长
  const dense: [number, number][] = [];
  const cumLen: number[] = [0];
  const sub = 64;
  for (const [x0, y0, x1, y1, x2, y2, x3, y3] of segs) {
    for (let i = 0; i < sub; i++) {
      const t = i / sub;
      const mt = 1 - t;
      const x = mt * mt * mt * x0 + 3 * mt * mt * t * x1 + 3 * mt * t * t * x2 + t * t * t * x3;
      const y = mt * mt * mt * y0 + 3 * mt * mt * t * y1 + 3 * mt * t * t * y2 + t * t * t * y3;
      if (dense.length > 0) {
        const prev = dense[dense.length - 1];
        cumLen.push(cumLen[cumLen.length - 1] + Math.hypot(x - prev[0], y - prev[1]));
      }
      dense.push([x, -y]); // Y 轴翻转向上
    }
  }
  // 闭合回起点
  const totalLen =
    cumLen[cumLen.length - 1] +
    Math.hypot(dense[0][0] - dense[dense.length - 1][0], dense[0][1] - dense[dense.length - 1][1]);

  const out: [number, number][] = [];
  let cursor = 0;
  for (let i = 0; i < count; i++) {
    const target = (i / count) * totalLen;
    while (cursor < cumLen.length - 1 && cumLen[cursor + 1] < target) {
      cursor++;
    }
    const nextIdx = (cursor + 1) % dense.length;
    const l0 = cumLen[cursor];
    const l1 = cursor < cumLen.length - 1 ? cumLen[cursor + 1] : totalLen;
    const alpha = l1 > l0 ? (target - l0) / (l1 - l0) : 0;
    const p0 = dense[cursor];
    const p1 = dense[nextIdx];
    out.push([p0[0] + (p1[0] - p0[0]) * alpha, p0[1] + (p1[1] - p0[1]) * alpha]);
  }
  return out;
}

/** 构造无缝闭合的超椭圆 3D 充气心形网格（W=128, Lt=30, At=0.46, Le=3）。 */
function buildHeartMesh(): {
  positions: Float32Array;
  normals: Float32Array;
  indices: Uint16Array;
} {
  const W = 128;
  const Lt = 30;
  const At = 0.46;
  const Le = 3;

  const raw = sampleHeartOutline(W);
  let minX = Infinity;
  let maxX = -Infinity;
  let minY = Infinity;
  let maxY = -Infinity;
  for (const [x, y] of raw) {
    if (x < minX) minX = x;
    if (x > maxX) maxX = x;
    if (y < minY) minY = y;
    if (y > maxY) maxY = y;
  }
  const cx = (minX + maxX) / 2;
  const cy = (minY + maxY) / 2;
  const invScale = 2 / (maxY - minY);
  const contour: [number, number][] = raw.map(([x, y]) => [(x - cx) * invScale, (y - cy) * invScale]);

  const profile = (ring: number) => {
    const theta = (ring / Lt) * (Math.PI / 2);
    return {
      s: Math.pow(Math.sin(theta), 2 / Le),
      z: At * Math.cos(theta),
    };
  };

  const posArr: number[] = [];
  const pushPos = (x: number, y: number, z: number) => {
    posArr.push(x, y, z);
  };

  // 正面中心极点（index 0）
  pushPos(0, 0, At);
  const ringStarts: number[] = [];

  for (let r = 1; r <= Lt; r++) {
    ringStarts.push(posArr.length / 3);
    const { s, z } = profile(r);
    for (const [x, y] of contour) {
      pushPos(x * s, y * s, z);
    }
  }
  for (let r = Lt - 1; r >= 1; r--) {
    ringStarts.push(posArr.length / 3);
    const { s, z } = profile(r);
    for (const [x, y] of contour) {
      pushPos(x * s, y * s, -z);
    }
  }

  // 背面中心极点
  const backPole = posArr.length / 3;
  pushPos(0, 0, -At);

  const idxArr: number[] = [];
  for (let i = 0; i < W; i++) {
    const next = (i + 1) % W;
    idxArr.push(0, ringStarts[0] + next, ringStarts[0] + i);
  }
  for (let r = 0; r < ringStarts.length - 1; r++) {
    const a = ringStarts[r];
    const b = ringStarts[r + 1];
    for (let i = 0; i < W; i++) {
      const next = (i + 1) % W;
      idxArr.push(a + i, a + next, b + i);
      idxArr.push(a + next, b + next, b + i);
    }
  }
  const lastRing = ringStarts[ringStarts.length - 1];
  for (let i = 0; i < W; i++) {
    const next = (i + 1) % W;
    idxArr.push(backPole, lastRing + i, lastRing + next);
  }

  // 面积加权平滑顶点法线
  const normals = new Float32Array(posArr.length);
  for (let i = 0; i < idxArr.length; i += 3) {
    const i0 = idxArr[i] * 3;
    const i1 = idxArr[i + 1] * 3;
    const i2 = idxArr[i + 2] * 3;
    const ax = posArr[i0];
    const ay = posArr[i0 + 1];
    const az = posArr[i0 + 2];
    const ux = posArr[i1] - ax;
    const uy = posArr[i1 + 1] - ay;
    const uz = posArr[i1 + 2] - az;
    const vx = posArr[i2] - ax;
    const vy = posArr[i2 + 1] - ay;
    const vz = posArr[i2 + 2] - az;
    const nx = uy * vz - uz * vy;
    const ny = uz * vx - ux * vz;
    const nz = ux * vy - uy * vx;
    normals[i0] += nx;
    normals[i0 + 1] += ny;
    normals[i0 + 2] += nz;
    normals[i1] += nx;
    normals[i1 + 1] += ny;
    normals[i1 + 2] += nz;
    normals[i2] += nx;
    normals[i2 + 1] += ny;
    normals[i2 + 2] += nz;
  }
  for (let i = 0; i < normals.length; i += 3) {
    const len = Math.hypot(normals[i], normals[i + 1], normals[i + 2]) || 1;
    normals[i] /= len;
    normals[i + 1] /= len;
    normals[i + 2] /= len;
  }

  return {
    positions: new Float32Array(posArr),
    normals,
    indices: new Uint16Array(idxArr),
  };
}

function createPerspective(fovRad: number, aspect: number, near: number, far: number): Float32Array {
  const f = 1 / Math.tan(fovRad / 2);
  const nf = 1 / (near - far);
  return new Float32Array([
    f / aspect, 0, 0, 0,
    0, f, 0, 0,
    0, 0, (far + near) * nf, -1,
    0, 0, 2 * far * near * nf, 0,
  ]);
}

function createTranslation(x: number, y: number, z: number): Float32Array {
  return new Float32Array([
    1, 0, 0, 0,
    0, 1, 0, 0,
    0, 0, 1, 0,
    x, y, z, 1,
  ]);
}

function buildModelAndNormal(
  rotX: number,
  rotY: number,
  tx: number,
  ty: number,
): { model: Float32Array; normalMat: Float32Array } {
  const cx = Math.cos(rotX);
  const sx = Math.sin(rotX);
  const cy = Math.cos(rotY);
  const sy = Math.sin(rotY);

  // R = Ry * Rx (column-major):
  // col0 = [ cy,       0,   -sy    ]
  // col1 = [ sy * sx,  cx,   cy*sx ]
  // col2 = [ sy * cx, -sx,   cy*cx ]  -> 正面 (0,0,1) 随 +rotY 向右、+rotX 向下旋转
  const c0x = cy;
  const c0y = 0;
  const c0z = -sy;

  const c1x = sy * sx;
  const c1y = cx;
  const c1z = cy * sx;

  const c2x = sy * cx;
  const c2y = -sx;
  const c2z = cy * cx;

  const model = new Float32Array([
    c0x, c0y, c0z, 0,
    c1x, c1y, c1z, 0,
    c2x, c2y, c2z, 0,
    tx, ty, 0, 1,
  ]);

  const normalMat = new Float32Array([
    c0x, c0y, c0z,
    c1x, c1y, c1z,
    c2x, c2y, c2z,
  ]);

  return { model, normalMat };
}

function compileShader(gl: WebGLRenderingContext, type: number, src: string): WebGLShader | null {
  const shader = gl.createShader(type);
  if (!shader) return null;
  gl.shaderSource(shader, src);
  gl.compileShader(shader);
  if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) {
    gl.deleteShader(shader);
    return null;
  }
  return shader;
}

function isDarkMode(): boolean {
  if (typeof document === "undefined") return false;
  return document.documentElement.dataset.theme === "dark";
}

function FallbackHeartSvg({ level }: { level: 0 | 1 | 2 | 3 }) {
  const scale = [0.94, 1, 1.05, 1.1][level];
  return (
    <svg
      viewBox="0 0 200 190"
      className="wb-heart-svg"
      style={{ ["--heart-scale" as string]: scale }}
      role="img"
      aria-hidden="true"
    >
      <defs>
        <radialGradient id="wb-heart-fb" cx="34%" cy="22%" r="85%">
          <stop offset="0%" stopColor="oklch(0.95 0.08 345)" />
          <stop offset="45%" stopColor="oklch(0.76 0.16 345)" />
          <stop offset="100%" stopColor="oklch(0.54 0.17 338)" />
        </radialGradient>
      </defs>
      <path
        d="M100 177C93 172 20 121 20 66C20 33 44 12 70 12C85 12 96 20 100 31C104 20 115 12 130 12C156 12 180 33 180 66C180 121 107 172 100 177Z"
        fill="url(#wb-heart-fb)"
      />
    </svg>
  );
}

const TAU = Math.PI * 2;

export default function Heart3D({ amount, level }: Props) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const [fallback, setFallback] = useState(false);
  const [dragging, setDragging] = useState(false);

  const initialLove = amountToLove(amount);
  const ctrlRef = useRef({
    targetLove: initialLove,
    curLove: initialLove,
    pulse: 0,
    dark: 0,
    prevAmount: amount,
    // 旋转角、角速度、拖拽增量缓冲、鼠标目标倾角
    rotX: 0.08,
    rotY: -0.22,
    velX: 0,
    velY: 0,
    dragX: 0,
    dragY: 0,
    aimX: 0,
    aimY: 0,
    // 点击弹跳位移
    punchX: 0,
    punchY: 0,
    punchVx: 0,
    punchVy: 0,
    breathPhase: 0,
    isDragging: false,
    pointerId: -1,
    downX: 0,
    downY: 0,
    lastX: 0,
    lastY: 0,
  });

  // 金额变化时：平滑更新色相/饱和度 + 注入高光脉冲与轻快旋转
  useEffect(() => {
    const c = ctrlRef.current;
    const prev = c.prevAmount;
    c.prevAmount = amount;
    c.targetLove = amountToLove(amount);
    if (prev !== amount) {
      c.pulse = Math.min(1.4, c.pulse + 0.55);
      c.velY = Math.max(-14, Math.min(14, c.velY + (amount > prev ? 2.4 : -1.8)));
    }
  }, [amount]);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;

    const gl = canvas.getContext("webgl", {
      alpha: true,
      antialias: true,
      premultipliedAlpha: false,
      powerPreference: "low-power",
    });
    if (!gl) {
      setFallback(true);
      return;
    }

    const vs = compileShader(gl, gl.VERTEX_SHADER, VERT_SRC);
    const fs = compileShader(gl, gl.FRAGMENT_SHADER, FRAG_SRC);
    if (!vs || !fs) {
      if (vs) gl.deleteShader(vs);
      if (fs) gl.deleteShader(fs);
      setFallback(true);
      return;
    }

    const prog = gl.createProgram();
    if (!prog) {
      gl.deleteShader(vs);
      gl.deleteShader(fs);
      setFallback(true);
      return;
    }
    gl.attachShader(prog, vs);
    gl.attachShader(prog, fs);
    gl.linkProgram(prog);
    if (!gl.getProgramParameter(prog, gl.LINK_STATUS)) {
      gl.deleteProgram(prog);
      gl.deleteShader(vs);
      gl.deleteShader(fs);
      setFallback(true);
      return;
    }
    gl.useProgram(prog);

    const mesh = buildHeartMesh();

    const posBuf = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, posBuf);
    gl.bufferData(gl.ARRAY_BUFFER, mesh.positions, gl.STATIC_DRAW);
    const aPos = gl.getAttribLocation(prog, "aPos");
    gl.enableVertexAttribArray(aPos);
    gl.vertexAttribPointer(aPos, 3, gl.FLOAT, false, 0, 0);

    const normBuf = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, normBuf);
    gl.bufferData(gl.ARRAY_BUFFER, mesh.normals, gl.STATIC_DRAW);
    const aNorm = gl.getAttribLocation(prog, "aNorm");
    gl.enableVertexAttribArray(aNorm);
    gl.vertexAttribPointer(aNorm, 3, gl.FLOAT, false, 0, 0);

    const idxBuf = gl.createBuffer();
    gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, idxBuf);
    gl.bufferData(gl.ELEMENT_ARRAY_BUFFER, mesh.indices, gl.STATIC_DRAW);

    const uProj = gl.getUniformLocation(prog, "uProj");
    const uView = gl.getUniformLocation(prog, "uView");
    const uModel = gl.getUniformLocation(prog, "uModel");
    const uNormalMat = gl.getUniformLocation(prog, "uNormalMat");
    const uScaleX = gl.getUniformLocation(prog, "uScaleX");
    const uScaleY = gl.getUniformLocation(prog, "uScaleY");
    const uLove = gl.getUniformLocation(prog, "uLove");
    const uPulse = gl.getUniformLocation(prog, "uPulse");
    const uDark = gl.getUniformLocation(prog, "uDark");

    const viewMat = createTranslation(0, 0, -4.35);
    gl.uniformMatrix4fv(uView, false, viewMat);

    gl.enable(gl.DEPTH_TEST);
    gl.depthFunc(gl.LEQUAL);
    gl.clearColor(0, 0, 0, 0);

    ctrlRef.current.dark = isDarkMode() ? 1 : 0;
    const syncTheme = () => {
      ctrlRef.current.dark = isDarkMode() ? 1 : 0;
    };
    const mo = new MutationObserver(syncTheme);
    mo.observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme"] });

    // 监听整个赞助卡片区域的鼠标移动，让爱心自然面向光标微倾
    const cardEl = canvas.closest(".wb-sponsor-card");
    const onCardMove = (e: Event) => {
      const pe = e as PointerEvent;
      if (pe.pointerType !== "mouse" || !cardEl) return;
      const r = cardEl.getBoundingClientRect();
      const nx = Math.max(-1, Math.min(1, ((pe.clientX - r.left) / r.width - 0.5) * 2));
      const ny = Math.max(-1, Math.min(1, ((pe.clientY - r.top) / r.height - 0.5) * 2));
      ctrlRef.current.aimY = nx * 0.36;
      ctrlRef.current.aimX = ny * 0.22;
    };
    const onCardLeave = () => {
      ctrlRef.current.aimX = 0;
      ctrlRef.current.aimY = 0;
    };
    cardEl?.addEventListener("pointermove", onCardMove);
    cardEl?.addEventListener("pointerleave", onCardLeave);

    const resize = () => {
      const rect = canvas.getBoundingClientRect();
      const dpr = Math.min(window.devicePixelRatio || 1, 2);
      const w = Math.max(1, Math.round(rect.width * dpr));
      const h = Math.max(1, Math.round(rect.height * dpr));
      if (canvas.width !== w || canvas.height !== h) {
        canvas.width = w;
        canvas.height = h;
      }
      gl.viewport(0, 0, w, h);
      const proj = createPerspective((32 * Math.PI) / 180, w / h, 0.1, 20);
      gl.uniformMatrix4fv(uProj, false, proj);
    };

    resize();
    const ro = new ResizeObserver(resize);
    ro.observe(canvas);

    let visible = true;
    const io = new IntersectionObserver(([entry]) => {
      visible = entry.isIntersecting;
    });
    io.observe(canvas);

    const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    let rafId = 0;
    let lastTime = performance.now();

    const frame = (now: number) => {
      rafId = requestAnimationFrame(frame);
      const dt = Math.min((now - lastTime) / 1000, 1 / 30);
      lastTime = now;
      if (!visible) return;

      const c = ctrlRef.current;

      if (c.isDragging) {
        const blend = 1 - Math.exp(-13 * dt);
        const stepY = c.dragY * blend;
        const stepX = c.dragX * blend;
        c.dragY -= stepY;
        c.dragX -= stepX;
        c.rotY += stepY;
        c.rotX = Math.max(-1.15, Math.min(1.15, c.rotX + stepX));
        const safeDt = Math.max(dt, 1 / 240);
        c.velY = Math.max(-18, Math.min(18, c.velY * 0.4 + (stepY / safeDt) * 0.6));
        c.velX = Math.max(-18, Math.min(18, c.velX * 0.4 + (stepX / safeDt) * 0.6));
      } else {
        const goalX = reducedMotion ? 0 : c.aimX;
        const goalY = reducedMotion ? 0 : c.aimY;
        const slowFactor = reducedMotion ? 1 : 1 - Math.min(1, Math.abs(c.velY) / 7);
        c.velY += (goalY - c.rotY) * (reducedMotion ? 1 : 9 * slowFactor) * dt;
        c.velX += (goalX - c.rotX) * (reducedMotion ? 1 : 24) * dt;
        c.velY *= Math.exp(-(reducedMotion ? 24 : 1.1 + 5.0 * slowFactor) * dt);
        c.velX *= Math.exp(-(reducedMotion ? 24 : 6.0) * dt);
        c.rotY += c.velY * dt;
        c.rotX = Math.max(-1.15, Math.min(1.15, c.rotX + c.velX * dt));
      }

      // 将 rotY 归约到靠近目标角的最短周期，防止回正时多转好多圈
      c.rotY -= Math.round((c.rotY - c.aimY) / TAU) * TAU;

      // 呼吸律动 + 轻微摇曳
      const idleSway = reducedMotion || c.isDragging ? 0 : Math.sin(now / 2500) * 0.06;
      let scaleX = 1;
      let scaleY = 1;
      if (!reducedMotion) {
        c.breathPhase += dt * (1 + c.curLove * 0.35);
        const w = Math.sin((c.breathPhase / 6.2) * TAU) * 0.5 + 0.5;
        const smooth = w * w * (3 - 2 * w);
        const amp = 0.01 + c.curLove * 0.02;
        scaleX = 1 + smooth * amp * 0.62;
        scaleY = 1 + smooth * amp;
      }

      // 点击弹跳弹簧物理
      if (reducedMotion) {
        c.punchX = c.punchY = c.punchVx = c.punchVy = 0;
      } else {
        c.punchVx += -c.punchX * 120 * dt;
        c.punchVy += -c.punchY * 120 * dt;
        const damp = Math.exp(-14 * dt);
        c.punchVx *= damp;
        c.punchVy *= damp;
        c.punchX += c.punchVx * dt;
        c.punchY += c.punchVy * dt;
      }

      c.pulse = Math.max(0, c.pulse - dt * 1.6);
      c.curLove += (c.targetLove - c.curLove) * Math.min(1, dt * 4.5);

      const { model, normalMat } = buildModelAndNormal(c.rotX, c.rotY + idleSway, c.punchX, c.punchY);

      gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
      gl.uniformMatrix4fv(uModel, false, model);
      gl.uniformMatrix3fv(uNormalMat, false, normalMat);
      gl.uniform1f(uScaleX, scaleX);
      gl.uniform1f(uScaleY, scaleY);
      gl.uniform1f(uLove, c.curLove);
      gl.uniform1f(uPulse, c.pulse);
      gl.uniform1f(uDark, c.dark);
      gl.drawElements(gl.TRIANGLES, mesh.indices.length, gl.UNSIGNED_SHORT, 0);
    };

    rafId = requestAnimationFrame(frame);

    return () => {
      cancelAnimationFrame(rafId);
      ro.disconnect();
      io.disconnect();
      mo.disconnect();
      cardEl?.removeEventListener("pointermove", onCardMove);
      cardEl?.removeEventListener("pointerleave", onCardLeave);
      gl.deleteBuffer(posBuf);
      gl.deleteBuffer(normBuf);
      gl.deleteBuffer(idxBuf);
      gl.deleteProgram(prog);
      gl.deleteShader(vs);
      gl.deleteShader(fs);
    };
  }, []);

  return (
    <div className="wb-heart-stage" data-level={level}>
      <div className="wb-heart-glow" aria-hidden="true" />
      <div className="wb-heart-floor" aria-hidden="true" />
      {fallback ? (
        <FallbackHeartSvg level={level} />
      ) : (
        <canvas
          ref={canvasRef}
          className={`wb-heart-canvas${dragging ? " is-dragging" : ""}`}
          aria-hidden="true"
          onPointerDown={(e) => {
            if (!e.isPrimary) return;
            const c = ctrlRef.current;
            c.isDragging = true;
            c.pointerId = e.pointerId;
            c.downX = e.clientX;
            c.downY = e.clientY;
            c.lastX = e.clientX;
            c.lastY = e.clientY;
            c.dragX = 0;
            c.dragY = 0;
            try {
              e.currentTarget.setPointerCapture(e.pointerId);
            } catch {
              // ignore
            }
            setDragging(true);
          }}
          onPointerMove={(e) => {
            const c = ctrlRef.current;
            if (!c.isDragging || e.pointerId !== c.pointerId) return;
            const w = Math.max(1, e.currentTarget.clientWidth);
            c.dragY += ((e.clientX - c.lastX) / w) * TAU * 0.65;
            c.dragX += ((e.clientY - c.lastY) / w) * TAU * 0.3;
            c.lastX = e.clientX;
            c.lastY = e.clientY;
          }}
          onPointerUp={(e) => {
            const c = ctrlRef.current;
            if (e.pointerId !== c.pointerId) return;
            c.isDragging = false;
            if (e.currentTarget.hasPointerCapture(e.pointerId)) {
              e.currentTarget.releasePointerCapture(e.pointerId);
            }
            setDragging(false);

            // 轻点（位移 < 8px）触发可爱的物理戳动弹跳 + 高光脉冲
            if (Math.hypot(e.clientX - c.downX, e.clientY - c.downY) < 8) {
              const rect = e.currentTarget.getBoundingClientRect();
              const nx = (e.clientX - rect.left) / rect.width - 0.5;
              const ny = (e.clientY - rect.top) / rect.height - 0.5;
              const mag = Math.max(Math.abs(nx), Math.abs(ny));
              const dx = mag > 0.02 ? nx / mag : 1;
              const dy = mag > 0.02 ? ny / mag : 0;
              const strength = 6 + mag * 14;
              c.velX = Math.max(-18, Math.min(18, c.velX + dy * strength * 0.3));
              c.velY = Math.max(-18, Math.min(18, c.velY + dx * strength));
              c.punchVx = Math.max(-6, Math.min(6, c.punchVx + nx * 8));
              c.punchVy = Math.max(-6, Math.min(6, c.punchVy - ny * 8));
              c.pulse = Math.min(1.4, c.pulse + 0.55);
            }
          }}
          onPointerCancel={(e) => {
            if (e.pointerId !== ctrlRef.current.pointerId) return;
            ctrlRef.current.isDragging = false;
            setDragging(false);
          }}
        />
      )}
    </div>
  );
}
