/**
 * 着色:整屋统一的赛璐珞画风。光照关系是真的(离线光追),呈现方式是画的(分阶、偏色、墨线)。
 *
 * - 静态表面(`baked`):光照来自离线光追烘焙的五组光,逐组乘以当前亮度与颜色,再按亮度分阶。
 *   反射取自屋子中央的环境探针,并按房间盒子校正,地板能照出窗和灯。
 *   会动的东西(人、猫、纸)不在烘焙里:它们的投影来自实时阴影,贴地处再叠一层接触阴影。
 * - 会动的物体(`lit`):每盏灯只分受光与背光两阶,背光偏靛蓝,朝窗一侧勾一道轮廓光。
 * - 墨线在后期里由深度求得(post.ts),人、猫、家具同一种笔触。
 */
import { Color, MeshStandardMaterial, Vector3, Vector4, type IUniform, type Texture, type WebGLProgramParametersWithUniforms } from "three";
import type { Atlas, Tile } from "./assets";
import { DESK, LAMP_AIM, LAMP_BULB, MONITOR, PENDANT, ROOM, STRIP, WINDOW } from "./space";

/** 参与接触阴影的球体数量 */
export const BLOBS = 14;
export const KEYS = 64;

export interface Shared {
  uTime: IUniform<number>;
  /** 各组光当前的颜色 × 亮度 */
  uLamp: IUniform<Color>;
  uPendant: IUniform<Color>;
  uWindow: IUniform<Color>;
  uScreen: IUniform<Color>;
  uStrip: IUniform<Color>;
  /** 环境探针位置 */
  uProbe: IUniform<Vector3>;
  /** xyz = 球心,w = 半径 */
  uBlobs: IUniform<Vector4[]>;
  /** 每个键帽的下压量(米) */
  uKeys: IUniform<Float32Array>;
}

export function createShared(): Shared {
  return {
    uTime: { value: 0 },
    uLamp: { value: new Color(0) },
    uPendant: { value: new Color(0) },
    uWindow: { value: new Color(0) },
    uScreen: { value: new Color(0) },
    uStrip: { value: new Color(0) },
    uProbe: { value: new Vector3(0, 1.35, 0) },
    uBlobs: { value: Array.from({ length: BLOBS }, () => new Vector4(0, -9, 0, 0)) },
    uKeys: { value: new Float32Array(KEYS) },
  };
}

const f = (n: number) => n.toFixed(4);
const v3 = (v: { x: number; y: number; z: number }) => `vec3(${f(v.x)}, ${f(v.y)}, ${f(v.z)})`;

/** 亮度分阶:每阶约一档曝光,阶与阶之间留一点软边 */
const GLSL_BANDS = /* glsl */ `
  vec3 bands(vec3 light) {
    float level = dot(light, vec3(0.2126, 0.7152, 0.0722)) + 1e-4;
    float stop_ = log2(level) * 0.95;
    float stepped = (floor(stop_) + smoothstep(0.38, 0.62, fract(stop_))) / 0.95;
    return light * exp2(stepped) / level;
  }
`;

/** GLSL 里共用的房间常量 */
export const GLSL_ROOM = /* glsl */ `
  const vec3 BOX_MIN = vec3(${f(-ROOM.x)}, 0.0, ${f(-ROOM.z)});
  const vec3 BOX_MAX = vec3(${f(ROOM.x)}, ${f(ROOM.h)}, ${f(ROOM.z)});
  const vec3 LAMP_AT = ${v3(LAMP_BULB)};
  const vec3 LAMP_DIR = normalize(${v3(LAMP_AIM)} - ${v3(LAMP_BULB)});
  const vec3 PENDANT_AT = ${v3(PENDANT)};
  const vec3 WINDOW_AT = vec3(${f(WINDOW.x)}, ${f((WINDOW.y0 + WINDOW.y1) / 2)}, ${f((WINDOW.z0 + WINDOW.z1) / 2)});
  const vec3 SCREEN_AT = ${v3(MONITOR)};
  const vec3 STRIP_AT = ${v3(STRIP)};
  /** 从屋内一点沿 dir 看到的墙面,换算成探针处的方向 */
  vec3 roomDirection(vec3 at, vec3 dir, vec3 probe) {
    vec3 far = max((BOX_MAX - at) / dir, (BOX_MIN - at) / dir);
    return at + dir * min(min(far.x, far.y), far.z) - probe;
  }
`;

type Shader = WebGLProgramParametersWithUniforms;

function replace(source: string, chunk: string, code: string): string {
  if (!source.includes(chunk)) throw new Error(`shader chunk not found: ${chunk}`);
  return source.replace(chunk, code);
}

function worldVarying(shader: Shader, extraPars = "", extraBody = ""): void {
  shader.vertexShader = replace(shader.vertexShader, "#include <common>", `#include <common>\nvarying vec3 vWorld;\n${extraPars}`);
  shader.vertexShader = replace(
    shader.vertexShader,
    "#include <project_vertex>",
    `${extraBody}
    vec4 roomPosition = vec4(transformed, 1.0);
    #ifdef USE_INSTANCING
      roomPosition = instanceMatrix * roomPosition;
    #endif
    vWorld = (modelMatrix * roomPosition).xyz;
    #include <project_vertex>`,
  );
}

const NORMAL_PACKED = /* glsl */ `
  vec3 packedDetail = texture2D(normalMap, vNormalMapUv).xyz;
  vec3 mapN = vec3(packedDetail.xy * 2.0 - 1.0, 0.0);
  mapN.z = sqrt(max(0.0, 1.0 - dot(mapN.xy, mapN.xy)));
  mapN.xy *= normalScale;
  normal = normalize(tbn * mapN);
`;

/** 模型里的平铺坐标把 8 米压进 0..1(便于量化),这里乘回来 */
const TILE_SPAN = 8;

export interface TileLook {
  /** 每米重复次数 */
  scale: number;
  tint: readonly [number, number, number];
  roughness: readonly [number, number];
  relief: number;
  /** 贴图旋转(弧度) */
  turn?: number;
}

/** 平铺材质:颜色 + 细节(法线 xy 与粗糙度合一张)。 */
export function tiled(tile: Tile, look: TileLook): MeshStandardMaterial {
  const clone = (source: Texture) => {
    const copy = source.clone();
    copy.repeat.setScalar(look.scale * TILE_SPAN);
    copy.rotation = look.turn ?? 0;
    copy.needsUpdate = true;
    return copy;
  };
  const material = new MeshStandardMaterial({ map: clone(tile.color), normalMap: clone(tile.detail), color: new Color().setRGB(...look.tint), roughness: 1, metalness: 0 });
  // 贴图不翻转,切线空间的 y 随之反向(与 GLTFLoader 的处理一致)
  material.normalScale.set(look.relief, -look.relief);
  material.userData.roughness = look.roughness;
  return material;
}

function patchPackedDetail(shader: Shader, roughness: readonly [number, number]): void {
  shader.fragmentShader = replace(shader.fragmentShader, "#include <roughnessmap_fragment>", `float roughnessFactor = mix(${f(roughness[0])}, ${f(roughness[1])}, texture2D(normalMap, vNormalMapUv).b);`);
  shader.fragmentShader = replace(shader.fragmentShader, "#include <normal_fragment_maps>", NORMAL_PACKED);
}

/** 静态表面:烘焙光照 + 实时阴影 + 校正反射。 */
export function baked(material: MeshStandardMaterial, atlas: Atlas, shared: Shared, keys = false): MeshStandardMaterial {
  const roughness = material.userData.roughness as readonly [number, number] | undefined;
  atlas.main.channel = 1;
  material.lightMap = atlas.main;
  const [lamp, pendant, window, screen, strip] = atlas.peaks;
  material.onBeforeCompile = (shader) => {
    Object.assign(shader.uniforms, shared, { uExtra: { value: atlas.extra } });
    worldVarying(shader, keys ? `attribute vec2 aKey;\nuniform float uKeys[${KEYS}];` : "", keys ? "int key = int(aKey.x * 128.0 + 0.5) - 1; if (key >= 0) transformed.y -= uKeys[key];" : "");
    if (roughness) patchPackedDetail(shader, roughness);
    shader.fragmentShader = replace(
      shader.fragmentShader,
      "void main() {",
      /* glsl */ `
      varying vec3 vWorld;
      uniform vec3 uLamp, uPendant, uWindow, uScreen, uStrip, uProbe;
      uniform vec4 uBlobs[${BLOBS}];
      uniform sampler2D uExtra;
      ${GLSL_ROOM}
      ${GLSL_BANDS}

      /** 烘焙只记录了平整表面的受光,这里按光的方向补出凹凸 */
      float relief(vec3 bumped, vec3 flat_, vec3 light) {
        vec3 l = normalize(light - vWorld);
        return clamp((dot(bumped, l) + 0.22) / (max(dot(flat_, l), 0.0) + 0.22), 0.3, 2.0);
      }
      float contact(vec3 n) {
        float open = 1.0;
        for (int i = 0; i < ${BLOBS}; i++) {
          vec3 d = uBlobs[i].xyz - vWorld;
          float l2 = dot(d, d);
          float k = min(uBlobs[i].w * uBlobs[i].w / l2, 1.0);
          open *= 1.0 - 0.8 * k * clamp(dot(n, d) * inversesqrt(l2) + 0.15, 0.0, 1.0);
        }
        return open;
      }
      vec3 glint(vec3 light, vec3 color, vec3 v, vec3 n, PhysicalMaterial material) {
        vec3 d = light - vWorld;
        vec3 l = normalize((viewMatrix * vec4(d, 0.0)).xyz);
        return saturate(dot(n, l)) / max(dot(d, d), 0.04) * color * BRDF_GGX(l, v, n, material);
      }
      void main() {`,
    );
    shader.fragmentShader = replace(shader.fragmentShader, "#include <lights_fragment_begin>", BAKED_LIGHT([lamp, pendant, window, screen, strip]));
    shader.fragmentShader = replace(shader.fragmentShader, "#include <lights_fragment_maps>", "");
    // 烘焙结果已含遮蔽,跳过引擎自带的环境遮蔽
    shader.fragmentShader = replace(shader.fragmentShader, "#include <aomap_fragment>", "");
  };
  material.customProgramCacheKey = () => `baked:${keys}:${roughness?.join() ?? ""}:${atlas.peaks.join()}`;
  return material;
}

const BAKED_LIGHT = (peaks: readonly number[]) => /* glsl */ `
  vec3 geometryPosition = -vViewPosition;
  vec3 geometryNormal = normal;
  vec3 geometryViewDir = normalize(vViewPosition);
  vec3 geometryClearcoatNormal = vec3(0.0);
  float dotNVms = saturate(dot(geometryNormal, geometryViewDir));
  material.dfg = textureLod(dfgLUT, vec2(material.roughness, dotNVms), 0.0).rg;
  material.multiScatteringCompensation = vec3(1.0);

  vec3 bumped = transformNormalByInverseViewMatrix(normal, viewMatrix);
  vec3 flatNormal = transformNormalByInverseViewMatrix(nonPerturbedNormal, viewMatrix);
  vec4 groups = texture2D(lightMap, vLightMapUv);
  groups *= groups * vec4(${peaks.slice(0, 4).map(f).join(", ")});
  vec2 extra = texture2D(uExtra, vLightMapUv).rg;
  float stripLight = extra.r * extra.r * ${f(peaks[4])};

  float lampOpen = 1.0;
  float pendantOpen = 1.0;
  #if defined(USE_SHADOWMAP) && NUM_SPOT_LIGHT_SHADOWS > 1
    if (receiveShadow) {
      lampOpen = getShadow(spotShadowMap[0], spotLightShadows[0].shadowMapSize, 1.0, spotLightShadows[0].shadowBias, spotLightShadows[0].shadowRadius, vSpotLightCoord[0]);
      pendantOpen = getShadow(spotShadowMap[1], spotLightShadows[1].shadowMapSize, 1.0, spotLightShadows[1].shadowBias, spotLightShadows[1].shadowRadius, vSpotLightCoord[1]);
    }
  #endif

  vec3 baked = uLamp * groups.x * relief(bumped, flatNormal, LAMP_AT) * mix(0.25, 1.0, lampOpen)
    + uPendant * groups.y * relief(bumped, flatNormal, PENDANT_AT) * mix(0.25, 1.0, pendantOpen)
    + uWindow * groups.z * relief(bumped, flatNormal, WINDOW_AT)
    + uScreen * groups.w * relief(bumped, flatNormal, SCREEN_AT)
    + uStrip * stripLight * relief(bumped, flatNormal, STRIP_AT);
  float touch = contact(flatNormal);
  // 由后面的 lights_fragment_end 统一施加
  vec3 irradiance = bands(baked) * touch * PI;
  vec3 radiance = vec3(0.0);
  vec3 clearcoatRadiance = vec3(0.0);

  #ifdef USE_ENVMAP
    vec3 mirror = reflect(-geometryViewDir, geometryNormal);
    mirror = transformDirectionByInverseViewMatrix(normalize(mix(mirror, geometryNormal, pow4(material.roughness))), viewMatrix);
    vec3 seen = textureLod(envMap, envMapRotation * roomDirection(vWorld, mirror, uProbe), roughnessToMip(material.roughness)).rgb * envMapIntensity;
    radiance = bands(seen) * extra.g * touch;
  #endif

  vec3 toLamp = normalize(LAMP_AT - vWorld);
  float hood = smoothstep(0.32, 0.7, dot(-toLamp, LAMP_DIR));
  reflectedLight.directSpecular += glint(LAMP_AT, uLamp * 2.6 * hood * lampOpen, geometryViewDir, geometryNormal, material);
  reflectedLight.directSpecular += glint(PENDANT_AT, uPendant * 2.0 * pendantOpen, geometryViewDir, geometryNormal, material);
`;

const LIT_PARS = /* glsl */ `
  varying vec3 vWorld;
  uniform vec3 uWindow;
  ${GLSL_ROOM}
  /** 桌板在烘焙里,不投实时阴影:点在桌面以下且连线穿过桌板时,上方的灯照不到 */
  float underDesk(vec3 light) {
    if (vWorld.y > ${f(DESK.y - 0.02)}) return 1.0;
    float t = (${f(DESK.y)} - vWorld.y) / max(light.y - vWorld.y, 0.01);
    vec2 hit = abs(mix(vWorld.xz, light.xz, t) - vec2(${f(DESK.x)}, ${f(DESK.z)})) - vec2(${f(DESK.w / 2)}, ${f(DESK.d / 2)});
    return smoothstep(-0.05, 0.05, max(hit.x, hit.y));
  }
`;

export interface LitOptions {
  /** 细节贴图的蓝通道是粗糙度 */
  roughness?: readonly [number, number];
  /** 背光面的底色:乘在固有色上。皮肤偏暖,其余偏靛蓝 */
  shade?: readonly [number, number, number];
  /** 五官不按几何法线受光(会出现脏影),改用脸的整体朝向 */
  face?: boolean;
  /** 轮廓光强度 */
  rim?: number;
  vertexPars?: string;
  vertexBody?: string;
  fragmentPars?: string;
  /** 在 `diffuseColor` 算出之后执行 */
  color?: string;
  /** 自发光叠加,可读 `diffuseColor` */
  emissive?: string;
  uniforms?: Record<string, IUniform>;
  key: string;
}

/** 会动的物体:实时灯光分阶,桌下遮挡,背光偏色。 */
export function lit(material: MeshStandardMaterial, shared: Shared, options: LitOptions): MeshStandardMaterial {
  material.onBeforeCompile = (shader) => {
    Object.assign(shader.uniforms, shared, options.uniforms);
    worldVarying(shader, options.vertexPars, options.vertexBody);
    if (options.roughness) patchPackedDetail(shader, options.roughness);
    shader.fragmentShader = replace(shader.fragmentShader, "void main() {", `${LIT_PARS}\n${options.face ? "uniform vec3 uFacing;" : ""}\n${options.fragmentPars ?? ""}\nvoid main() {`);
    if (options.color) shader.fragmentShader = replace(shader.fragmentShader, "#include <color_fragment>", `#include <color_fragment>\n${options.color}`);
    if (options.emissive) shader.fragmentShader = replace(shader.fragmentShader, "#include <emissivemap_fragment>", `#include <emissivemap_fragment>\n${options.emissive}`);
    shader.fragmentShader = replace(shader.fragmentShader, "#include <lights_fragment_begin>", litLights(options));
    // 环境光只取一个均匀的底,不随法线变化:分阶才干净
    shader.fragmentShader = replace(shader.fragmentShader, "#include <lights_fragment_maps>", LIT_AMBIENT);
  };
  material.customProgramCacheKey = () => `lit:${options.key}`;
  return material;
}

const LIT_AMBIENT = /* glsl */ `
  #ifdef USE_ENVMAP
    vec3 surround = textureLod(envMap, vec3(0.0, 1.0, 0.0), ENVMAP_MAX_LOD).rgb * 0.5 + textureLod(envMap, vec3(0.0, -1.0, 0.0), ENVMAP_MAX_LOD).rgb * 0.5;
    irradiance += PI * surround * envMapIntensity * SHADE;
    float edge = pow(1.0 - saturate(dot(normal, geometryViewDir)), 2.6);
    vec3 outward = transformDirectionByInverseViewMatrix(normal, viewMatrix);
    float toWindow = saturate(dot(outward, normalize(WINDOW_AT - vWorld)) * 0.8 + 0.35);
    reflectedLight.directSpecular += RIM * smoothstep(0.26, 0.36, edge * toWindow) * uWindow * vec3(0.5, 0.62, 0.8);
    if (material.roughness < 0.5) radiance += getIBLRadiance(geometryViewDir, geometryNormal, material.roughness);
  #endif
`;

/** 四盏聚光灯固定顺序:台灯、吊灯(有阴影)、窗、屏幕。展开循环以便逐盏加桌下遮挡。 */
function litLights({ shade = [0.72, 0.74, 1], face = false, rim = 0 }: LitOptions): string {
  const direct = (index: number, at: string, shadow: string) => /* glsl */ `
    getSpotLightInfo(spotLights[${index}], geometryPosition, directLight);
    if (directLight.visible) {
      float open = underDesk(${at})${shadow};
      // 门槛略高于零:擦着光的褶皱不会冒出零碎亮斑
      float facing = smoothstep(0.12, 0.19, dot(shadeNormal, directLight.direction)) * smoothstep(0.3, 0.6, open);
      // 每盏灯的亮度有上限:贴着手机或台灯也不会把颜色冲白
      vec3 power = directLight.color / (1.0 + dot(directLight.color, vec3(0.2126, 0.7152, 0.0722)) * 0.24);
      // 受光面给整块亮,背光面留一点带色的底
      reflectedLight.directDiffuse += power * BRDF_Lambert(material.diffuseColor) * mix(SHADE * 0.16, vec3(0.72), facing);
    }`;
  const shadow = (index: number) =>
    ` * (receiveShadow ? getShadow(spotShadowMap[${index}], spotLightShadows[${index}].shadowMapSize, 1.0, spotLightShadows[${index}].shadowBias, spotLightShadows[${index}].shadowRadius, vSpotLightCoord[${index}]) : 1.0)`;
  return /* glsl */ `
    vec3 geometryPosition = -vViewPosition;
    vec3 geometryNormal = normal;
    vec3 geometryViewDir = normalize(vViewPosition);
    vec3 geometryClearcoatNormal = vec3(0.0);
    float dotNVms = saturate(dot(geometryNormal, geometryViewDir));
    material.dfg = textureLod(dfgLUT, vec2(material.roughness, dotNVms), 0.0).rg;
    material.multiScatteringCompensation = vec3(1.0);
    const vec3 SHADE = vec3(${shade.map(f).join(", ")});
    const float RIM = ${f(rim)};
    vec3 shadeNormal = ${face ? "normalize(mix(normal, normalize((viewMatrix * vec4(uFacing, 0.0)).xyz), 0.93))" : "geometryNormal"};
    IncidentLight directLight;
    #if NUM_SPOT_LIGHTS > 3
      #if defined(USE_SHADOWMAP) && NUM_SPOT_LIGHT_SHADOWS > 1
        { ${direct(0, "LAMP_AT", shadow(0))} }
        { ${direct(1, "PENDANT_AT", shadow(1))} }
      #else
        { ${direct(0, "LAMP_AT", "")} }
        { ${direct(1, "PENDANT_AT", "")} }
      #endif
      { ${direct(2, "WINDOW_AT", "")} }
      { ${direct(3, "SCREEN_AT", "")} }
    #endif
    vec3 irradiance = getAmbientLightIrradiance(ambientLightColor);
    vec3 radiance = vec3(0.0);
    vec3 clearcoatRadiance = vec3(0.0);
  `;
}
