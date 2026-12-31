/**
 * 粒子的顶点 / 片元着色器。所有运动都是时间与少量 uniform 的纯函数,CPU 不逐粒子计算:
 * 猫 = 双骨蒙皮 + 头部转动 + 尾迹;景 = 从猫身上散开,沿弧线汇成楼群与小屋。
 */
import { FIXED, KIND } from "./cat-format";
import { CHIMNEY, DOOR, TONE } from "./scenery";
import { PITCH } from "./cat-mind";

const glsl = (value: number) => (Number.isInteger(value) ? `${value}.0` : String(value));
const vec3 = (value: readonly number[]) => `vec3(${value.map(glsl).join(", ")})`;

const COMMON = /* glsl */ `#version 300 es
precision highp float;
precision highp int;

// 坐标统一用视口像素;uOrigin 是画布左上角的位置
uniform vec2 uView;
uniform vec2 uOrigin;
uniform float uDpr;
uniform float uTime;
uniform vec3 uAccent;
// 指针位置与推开粒子的力度
uniform vec3 uPointer;

out vec3 vColor;
out float vAlpha;
out float vRadius;
out float vSize;
out float vHalo;
out float vGlow;

const float TAU = 6.2831853;
const vec3 CAMERA = vec3(0.0, ${glsl(Math.sin(PITCH))}, ${glsl(Math.cos(PITCH))});
const vec3 LIGHT = vec3(-0.45, 0.75, 0.48);

float hash(float n) { return fract(sin(n * 12.9898) * 43758.5453); }
vec3 turnY(vec3 p, float a) { float c = cos(a), s = sin(a); return vec3(p.x * c + p.z * s, p.y, p.z * c - p.x * s); }
float ease(float t) { t = clamp(t, 0.0, 1.0); return t * t * t * (t * (t * 6.0 - 15.0) + 10.0); }
// 地板坐标 → 屏幕(y 向下)
vec2 project(vec3 p) { return vec2(p.x, p.z * CAMERA.y - p.y * CAMERA.z); }

vec2 part(vec2 px, float reach) {
  vec2 away = px - uPointer.xy;
  float d2 = dot(away, away);
  return px + away / sqrt(d2 + 1.0) * uPointer.z * reach * exp(-d2 / (reach * reach * 3.2));
}

void emit(vec2 px, float radius, float halo) {
  vec2 ndc = (px - uOrigin) / uView * 2.0 - 1.0;
  gl_Position = vec4(ndc.x, -ndc.y, 0.0, 1.0);
  vRadius = max(radius * uDpr, 0.5);
  vHalo = halo;
  vSize = vRadius * (halo > 0.0 ? 7.0 : 2.0) + 1.5;
  gl_PointSize = vSize;
}
`;

export const CAT_VERTEX = (joints: number) => /* glsl */ `${COMMON}
layout(location = 0) in vec3 aAt;
layout(location = 1) in vec3 aNormal;
layout(location = 2) in uvec2 aJoint;
layout(location = 3) in vec2 aMix;   // 第一根骨的权重、白毛
layout(location = 4) in uint aKind;
layout(location = 5) in vec2 aFace;  // 头部权重、眼睛纵坐标

uniform vec4 uBones[${joints * 3}];
uniform vec3 uPivot;
uniform vec2 uLook;
uniform float uLid;
// 起点与终点:位置、每单位像素;uFlight 在两者之间飞
uniform vec3 uFrom;
uniform vec3 uTo;
uniform float uFlight;
uniform float uScatter;
uniform float uHeading;
uniform float uHover;
uniform float uNight;
// 新年主题:红毛、金色受光、金瞳
uniform float uFestive;
uniform float uFade;
// 最近走过的位置(相对现在),每 25 毫秒一个
uniform vec2 uTrail[16];

vec3 bone(uint j, vec4 p) { int k = int(j) * 3; return vec3(dot(uBones[k], p), dot(uBones[k + 1], p), dot(uBones[k + 2], p)); }

vec2 trail(float t) {
  float at = clamp(t, 0.0, 1.0) * 15.0;
  int i = int(min(at, 14.0));
  return mix(uTrail[i], uTrail[i + 1], at - float(i));
}

void main() {
  float id = float(gl_VertexID);
  float a = hash(id), b = hash(id + 0.37), c = hash(id + 0.71);
  bool face = aKind >= ${KIND.iris}u;

  vec4 at = vec4(aAt / ${glsl(FIXED)}, 1.0);
  vec3 p = mix(bone(aJoint.y, at), bone(aJoint.x, at), aMix.x);
  vec3 n = normalize(mix(bone(aJoint.y, vec4(aNormal, 0.0)), bone(aJoint.x, vec4(aNormal, 0.0)), aMix.x));

  // 头:先俯仰再偏航,绕颈部支点
  float cp = cos(uLook.y * aFace.x), sp = sin(uLook.y * aFace.x);
  mat3 nod = mat3(1.0, 0.0, 0.0, 0.0, cp, -sp, 0.0, sp, cp);
  p = turnY(nod * (p - uPivot), uLook.x * aFace.x) + uPivot;
  n = turnY(nod * n, uLook.x * aFace.x);

  // 毛尖起伏;少数粒子会离体上浮,像被风带走的绒毛
  float loose = face ? 0.0 : pow(a, 7.0);
  p += n * (0.004 * sin(uTime * 1.9 + b * TAU) + 0.03 * loose * (1.0 + sin(uTime * 1.3 + c * TAU)));
  float mote = face ? 0.0 : step(0.965, b);
  float life = fract(uTime * (0.16 + 0.14 * c) + a);
  p += mote * vec3(sin(life * 5.0 + c * TAU) * 0.05, life * 0.34, 0.0);

  p = turnY(p, uHeading);
  n = turnY(n, uHeading);

  float e = ease(uFlight * 1.45 - 0.45 * c);
  float arc = sin(e * 3.14159265);
  float scale = mix(uFrom.z, uTo.z, e);
  float angle = a * TAU + arc * 1.6;
  vec2 fling = vec2(cos(angle), sin(angle)) * (0.35 + 0.65 * b);
  vec2 px = mix(uFrom.xy, uTo.xy, e) + project(p) * scale;
  px += fling * (arc * (120.0 + 210.0 * c) + uScatter * 130.0);
  // 跑动时松散的粒子落在后面,拖出一道流光
  float lag = face ? 0.0 : pow(b, 8.0);
  px += trail(lag) * (1.0 - uFlight);
  px = part(px, face ? 5.0 : 26.0);

  float facing = dot(n, CAMERA);
  float light = max(dot(n, LIGHT), 0.0);
  float rim = pow(1.0 - clamp(facing, 0.0, 1.0), 2.5);
  float white = aMix.y;

  // 新年主题受光处仍是正红,只有轮廓泛金
  vec3 lit = mix(vec3(0.42, 0.78, 1.0), mix(vec3(1.0, 0.2, 0.14), vec3(1.0, 0.74, 0.3), rim), uFestive);
  vec3 nightFur = mix(mix(uAccent * 0.62, vec3(0.74, 0.03, 0.05), uFestive), mix(vec3(0.93, 0.96, 1.0), vec3(1.0, 0.9, 0.68), uFestive), white);
  vec3 dayFur = mix(vec3(0.085, 0.13, 0.29), vec3(0.58, 0.67, 0.84), white);
  // 受光处偏青、暗处偏蓝:体积靠颜色而不只靠疏密
  nightFur = mix(nightFur, mix(lit, vec3(1.0), white), light * 0.55 + rim * 0.35);
  dayFur = mix(dayFur, uAccent, (1.0 - white) * (rim * 0.45 + light * 0.16));
  vec3 color = mix(dayFur, nightFur, uNight);
  float alpha = mix(mix(0.92, 0.7, white), mix(0.3, 0.5, white) + 0.55 * light + 0.5 * rim, uNight);
  float radius = mix(0.94 - 0.18 * light, 0.78 + 0.34 * light, uNight);
  vGlow = 0.5 * uNight;

  if (aKind == ${KIND.ear}u) color = mix(vec3(0.95, 0.5, 0.58), mix(vec3(1.0, 0.56, 0.64), vec3(1.0, 0.8, 0.36), uFestive), uNight);
  else if (face) {
    // 眨眼:上眼睑从上往下盖
    float lidded = step(aFace.y, 1.02 - uLid);
    alpha = 1.0;
    radius = 0.8;
    if (aKind == ${KIND.iris}u) {
      color = mix(mix(vec3(0.0, 0.62, 0.55), vec3(0.1, 0.8, 0.62), 1.0 - aFace.y), mix(mix(vec3(0.16, 0.82, 0.98), vec3(1.0, 0.72, 0.12), uFestive), mix(vec3(0.45, 1.0, 0.78), vec3(1.0, 0.93, 0.5), uFestive), 1.0 - aFace.y), uNight);
      alpha = lidded;
      vGlow = 0.35 * uNight;
    } else if (aKind == ${KIND.pupil}u) {
      color = vec3(0.02, 0.03, 0.07);
      alpha = lidded;
      vGlow = 0.0;
    } else if (aKind == ${KIND.glint}u) {
      color = vec3(1.0);
      radius = 0.7;
      alpha = lidded;
    } else if (aKind == ${KIND.nose}u) {
      color = vec3(1.0, 0.5, 0.58);
      radius = 0.7;
    } else {
      color = mix(vec3(0.3, 0.35, 0.48), vec3(0.88, 0.93, 1.0), uNight);
      alpha = 0.6 * (1.0 - 0.6 * aFace.y);
      radius = 0.42;
    }
  }

  float shown = aKind == ${KIND.whisker}u ? smoothstep(-0.3, 0.1, facing) : smoothstep(0.0, 0.25, facing);
  shown = mix(shown, 1.0, max(arc, uScatter) * 0.8);
  color = mix(color, mix(lit, vec3(1.0, 0.78, 0.45), step(0.5, a)), arc * 0.6 * uNight);
  color += uHover * 0.1 * uNight;
  alpha *= shown * uFade * (1.0 - uScatter);
  alpha *= mix(1.0, 1.0 - lag * 0.8, clamp(length(uTrail[8]) / 90.0, 0.0, 1.0));
  alpha *= mix(1.0, sin(life * 3.14159265) * 0.8, mote);

  vColor = color;
  vAlpha = min(alpha, 1.0);
  emit(px, radius * pow(scale / 150.0, 0.78) * (1.0 + 0.5 * arc), 0.0);
}
`;

export const SCENERY_VERTEX = /* glsl */ `${COMMON}
layout(location = 0) in vec3 aAt;
layout(location = 1) in vec3 aNormal;
layout(location = 2) in vec3 aMeta;  // 色调、出场次序、归属

// 出发点(猫):位置、每单位像素
uniform vec3 uFrom;
// 猫落座的位置:流光从这里出发
uniform vec2 uPerch;
// 楼群、小屋:中心与每单位像素
uniform vec3 uPlace[2];
uniform vec2 uSpin;
uniform vec2 uFocus;
uniform vec2 uDive;
uniform float uAssemble;
uniform float uGrow;

vec2 stream(vec2 end, float t, float b, float c) {
  vec2 bend = mix(uPerch, end, 0.5) - vec2(0.0, 0.34 * distance(uPerch, end));
  vec2 at = mix(mix(uPerch, bend, t), mix(bend, end, t), t);
  float spread = sin(t * 3.14159265) * 26.0 + 6.0;
  return at + vec2(sin(b * TAU + t * 5.0), cos(c * TAU + t * 4.0)) * spread;
}

void main() {
  float id = float(gl_VertexID);
  float a = hash(id + 0.13), b = hash(id + 0.59), c = hash(id + 0.83);
  float tone = aMeta.x, order = aMeta.y;
  int group = int(aMeta.z + 0.5);

  vec2 target;
  vec3 color;
  float alpha;
  float radius;
  float halo = 0.0;
  float delay;
  float dive = 0.0;

  if (group < 2) {
    float focus = group == 0 ? uFocus.x : uFocus.y;
    float other = group == 0 ? uFocus.y : uFocus.x;
    dive = group == 0 ? uDive.x : uDive.y;
    float left = group == 0 ? uDive.y : uDive.x;
    vec3 p = aAt;
    if (group == 0) {
      float grown = ease((uGrow - order * 0.55) / 0.45);
      p.y *= mix(0.03, 1.0, grown) * (1.0 + 0.09 * focus * sin(uTime * 2.8 - order * 15.0));
    }
    float drift = 1.0;
    // 楼群自下而上亮起来:前后楼叠在一起时,靠楼顶分得清一栋一栋
    float rise = group == 0 ? mix(0.32, 1.0, max(smoothstep(0.0, 0.75, aAt.y), aNormal.y * 0.8)) : 1.0;
    if (tone > ${glsl(TONE.smoke - 0.5)}) {
      float t = fract(uTime * 0.13 + a);
      p = ${vec3(CHIMNEY)} + vec3(t * 0.16 + sin(t * 7.0 + b * TAU) * 0.05 * (0.4 + t), t * 0.62, (c - 0.5) * 0.1);
      drift = sin(t * 3.14159265) * (0.35 + 0.65 * focus);
    }
    p += aNormal * 0.006 * sin(uTime * 1.6 + a * TAU);
    vec3 n = aNormal;
    float spin = group == 0 ? uSpin.x : uSpin.y;
    p = turnY(p, spin);
    n = turnY(n, spin);
    vec3 place = group == 0 ? uPlace[0] : uPlace[1];
    target = place.xy + project(p) * place.z * (1.0 + 0.05 * focus + 2.4 * dive * dive);

    float facing = dot(n, CAMERA);
    float light = max(dot(n, LIGHT), 0.0);
    if (tone > ${glsl(TONE.smoke - 0.5)}) {
      color = vec3(0.72, 0.74, 0.95);
      alpha = 0.34 * drift;
      radius = 1.1;
    } else if (tone > ${glsl(TONE.warm - 0.5)}) {
      float flicker = 0.9 + 0.1 * sin(uTime * 3.1 + b * 4.0);
      color = mix(vec3(1.0, 0.62, 0.24), vec3(1.0, 0.86, 0.6), a);
      alpha = (0.62 + 0.38 * focus) * flicker;
      radius = 0.95;
      halo = 0.1 + 0.16 * focus;
    } else {
      vec3 low = group == 0 ? uAccent * 0.8 : vec3(0.36, 0.31, 0.78);
      vec3 high = group == 0 ? vec3(0.62, 0.95, 1.0) : vec3(0.85, 0.83, 1.0);
      color = mix(low, high, clamp(tone * rise + light * 0.22, 0.0, 1.0));
      // 背面不全隐去:像玻璃一样透出一点结构
      alpha = (0.34 + 0.34 * tone + 0.42 * light) * rise * mix(0.1, 1.0, smoothstep(-0.05, 0.25, facing));
      radius = 0.72 + 0.3 * tone;
    }
    alpha *= dot(aNormal, aNormal) * (1.0 + 0.35 * focus) * (1.0 - 0.5 * other) * (1.0 - left) * (1.0 - 0.75 * dive * dive);
    delay = 0.1 + order * 0.34 + a * 0.16;
  } else {
    vec2 field = vec2(b, c) * (uView + 80.0) - 40.0;
    target = field + vec2(sin(uTime * 0.17 + a * TAU), cos(uTime * 0.13 + b * TAU)) * 26.0;
    float t = fract(uTime * (0.2 + 0.2 * b) + a);
    float flow = max(uFocus.x, uFocus.y);
    vec2 city = uPlace[0].xy - vec2(0.0, uPlace[0].z * 0.3);
    vec2 door = uPlace[1].xy + project(turnY(${vec3(DOOR)}, uSpin.y)) * uPlace[1].z;
    target = mix(target, stream(city, t, b, c), uFocus.x);
    target = mix(target, stream(door, t, b, c), uFocus.y);
    vec3 warm = vec3(1.0, 0.76, 0.42), cool = vec3(0.42, 0.8, 1.0);
    color = mix(mix(uAccent, vec3(0.8, 0.86, 1.0), c), mix(cool, warm, uFocus.y / max(flow, 0.001)), flow);
    alpha = mix(0.1 + 0.22 * pow(0.5 + 0.5 * sin(uTime * (0.6 + b) + a * TAU), 3.0), 0.75 * sin(t * 3.14159265), flow);
    alpha *= 1.0 - max(uDive.x, uDive.y);
    radius = 0.55 + 0.5 * c * c;
    halo = 0.12 * step(0.86, c);
    delay = a * 0.3;
  }

  float e = ease((uAssemble - delay) / 0.4);
  float arc = sin(e * 3.14159265);
  float angle = a * TAU + arc * 2.2;
  vec2 start = uFrom.xy + vec2((b - 0.5) * 0.7, -0.1 - 0.6 * c) * uFrom.z;
  vec2 px = mix(start, target, e) + vec2(cos(angle), sin(angle)) * arc * (70.0 + 300.0 * c * c);
  px = part(px, 34.0);

  vColor = mix(color, vec3(0.8, 0.92, 1.0), arc * 0.4);
  vAlpha = clamp(alpha * smoothstep(0.0, 0.12, e), 0.0, 1.0);
  vGlow = 0.8;
  float scale = group == 0 ? uPlace[0].z : group == 1 ? uPlace[1].z : 190.0;
  emit(px, radius * clamp(pow(scale / 190.0, 0.7), 0.7, 1.5) * (1.0 + 0.6 * arc + dive), halo);
}
`;

export const FRAGMENT = /* glsl */ `#version 300 es
precision highp float;
in vec3 vColor;
in float vAlpha;
in float vRadius;
in float vSize;
in float vHalo;
in float vGlow;
out vec4 outColor;

void main() {
  float d = length(gl_PointCoord - 0.5) * vSize;
  float glow = max(0.0, 1.0 - d / (vSize * 0.5));
  float a = min(1.0, 1.0 - smoothstep(vRadius - 0.6, vRadius + 0.6, d) + vHalo * glow * glow) * vAlpha;
  // 预乘输出;vGlow 越大越接近叠加发光
  outColor = vec4(vColor * a, a * (1.0 - vGlow));
}
`;
