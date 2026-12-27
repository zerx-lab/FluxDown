/**
 * 素材加载。
 *
 * - 模型:meshopt 压缩的 GLB;贴图:WebP。来源与授权见 `../assets/CREDITS.md`。
 * - 光照贴图按光源分张存成灰度图(彼此不串色),加载后在 GPU 上合成两张 RGBA:
 *   `main` = 台灯 / 吊灯 / 窗 / 屏幕,`extra` = 灯带 / 环境遮蔽。每组光可以独立开关、调色。
 */
import {
  LinearFilter,
  LinearMipmapLinearFilter,
  Mesh,
  NoColorSpace,
  OrthographicCamera,
  PlaneGeometry,
  RepeatWrapping,
  SRGBColorSpace,
  ShaderMaterial,
  Texture,
  WebGLRenderTarget,
  type AnimationClip,
  type Object3D,
  type WebGLRenderer,
} from "three";
import { MeshoptDecoder } from "three/examples/jsm/libs/meshopt_decoder.module.js";
import { GLTFLoader } from "three/examples/jsm/loaders/GLTFLoader.js";
import peaks from "../assets/light-peaks.json";

/** 素材从哪来:浏览器走带哈希的 URL,离屏渲染直接读盘。 */
export interface AssetSource {
  buffer(name: string): Promise<ArrayBuffer>;
  /** `max`:解码后的最长边上限 */
  image(name: string, max?: number): Promise<TexImageSource>;
}

export interface Model {
  scene: Object3D;
  clips: AnimationClip[];
}

export interface Atlas {
  main: Texture;
  extra: Texture;
  /** 各通道的归一化上限:[台灯, 吊灯, 窗, 屏幕, 灯带] */
  peaks: readonly [number, number, number, number, number];
}

export type TileName = "wall" | "concrete" | "floor" | "ceil" | "walnut" | "rug" | "curtain" | "mesh" | "mat";
export interface Tile {
  color: Texture;
  /** xy = 法线,z = 粗糙度 */
  detail: Texture;
}

export interface Assets {
  room: Model;
  hero: Model;
  cat: Model;
  box: Model;
  atlases: { shell: Atlas; furn: Atlas };
  tiles: Record<TileName, Tile>;
  city: Texture;
}

const TILE_FILES: Record<TileName, string> = {
  wall: "plastered_wall_05",
  ceil: "plastered_wall_05",
  concrete: "concrete_wall_009",
  floor: "herringbone_parquet",
  walnut: "walnut_veneer",
  rug: "curly_teddy_natural",
  curtain: "cotton_jersey",
  mesh: "knitted_fleece",
  mat: "jogging_melange",
};
const LIGHTS = ["lamp", "pendant", "window", "screen", "strip"] as const;

function texture(image: TexImageSource, srgb: boolean, anisotropy = 1): Texture {
  const result = new Texture(image as HTMLImageElement);
  result.flipY = false;
  result.colorSpace = srgb ? SRGBColorSpace : NoColorSpace;
  result.wrapS = result.wrapT = RepeatWrapping;
  result.anisotropy = anisotropy;
  result.needsUpdate = true;
  return result;
}

export async function loadAssets(renderer: WebGLRenderer, source: AssetSource, compact: boolean): Promise<Assets> {
  const lightSize = compact ? 1024 : 2048;
  const anisotropy = compact ? 4 : Math.min(8, renderer.capabilities.getMaxAnisotropy());
  const loader = new GLTFLoader().setMeshoptDecoder(MeshoptDecoder);

  const model = async (name: string): Promise<Model> => {
    const { scene, animations } = await loader.parseAsync(await source.buffer(name), "");
    return { scene, clips: animations };
  };
  const tex = async (name: string, srgb: boolean) => texture(await source.image(name), srgb, anisotropy);

  const pack = createPacker(renderer);
  const atlas = async (name: "shell" | "furn"): Promise<Atlas> => {
    const load = (light: string, max?: number) => source.image(`lm_${name}_${light}.webp`, max);
    const [lamp, pendant, window, screen, strip, ao] = await Promise.all([load("lamp", lightSize), load("pendant", lightSize), load("window", lightSize), load("screen", lightSize), load("strip"), load("ao")]);
    const [a, b, c, d, e] = LIGHTS.map((light) => peaks[`${name}_${light}`]);
    return { main: pack([lamp, pendant, window, screen], anisotropy), extra: pack([strip, ao], anisotropy), peaks: [a, b, c, d, e] };
  };

  const files = [...new Set(Object.values(TILE_FILES))];
  const [room, hero, cat, box, shell, furn, sets, city] = await Promise.all([
    model("room.glb"),
    model("hero.glb"),
    model("cat.glb"),
    model("cardboard_box_01.glb"),
    atlas("shell"),
    atlas("furn"),
    Promise.all(
      files.map(async (file): Promise<[string, Tile]> => {
        const [color, detail] = await Promise.all([tex(`${file}_c.webp`, true), tex(`${file}_n.webp`, false)]);
        return [file, { color, detail }];
      }),
    ),
    tex("city.webp", true),
  ]);
  pack.dispose();

  const byFile = new Map(sets);
  const tile = (name: TileName): Tile => {
    const found = byFile.get(TILE_FILES[name]);
    if (!found) throw new Error(`missing texture set: ${name}`);
    return found;
  };
  return {
    room,
    hero,
    cat,
    box,
    atlases: { shell, furn },
    tiles: { wall: tile("wall"), ceil: tile("ceil"), concrete: tile("concrete"), floor: tile("floor"), walnut: tile("walnut"), rug: tile("rug"), curtain: tile("curtain"), mesh: tile("mesh"), mat: tile("mat") },
    city,
  };
}

/** 把至多四张灰度图合进一张带 mipmap 的 RGBA 纹理。 */
function createPacker(renderer: WebGLRenderer) {
  const empty = new Texture();
  const material = new ShaderMaterial({
    uniforms: { a: { value: empty }, b: { value: empty }, c: { value: empty }, d: { value: empty } },
    vertexShader: "varying vec2 vUv; void main() { vUv = uv; gl_Position = vec4(position.xy, 0.0, 1.0); }",
    fragmentShader: "uniform sampler2D a, b, c, d; varying vec2 vUv; void main() { gl_FragColor = vec4(texture2D(a, vUv).r, texture2D(b, vUv).r, texture2D(c, vUv).r, texture2D(d, vUv).r); }",
    depthTest: false,
    depthWrite: false,
    toneMapped: false,
  });
  const quad = new Mesh(new PlaneGeometry(2, 2), material);
  const camera = new OrthographicCamera();

  const pack = (images: readonly TexImageSource[], anisotropy: number): Texture => {
    const sources = images.map((image) => {
      const source = texture(image, false);
      source.generateMipmaps = false;
      source.minFilter = LinearFilter;
      return source;
    });
    const { width, height } = images[0] as ImageBitmap;
    const target = new WebGLRenderTarget(width, height, { depthBuffer: false, generateMipmaps: true, minFilter: LinearMipmapLinearFilter, anisotropy });
    const { a, b, c, d } = material.uniforms;
    [a, b, c, d].forEach((slot, i) => {
      slot.value = sources[i] ?? empty;
    });
    renderer.setRenderTarget(target);
    renderer.render(quad, camera);
    renderer.setRenderTarget(null);
    for (const source of sources) source.dispose();
    for (const image of images) if ("close" in image) image.close();
    return target.texture;
  };
  pack.dispose = () => {
    quad.geometry.dispose();
    material.dispose();
    empty.dispose();
  };
  return pack;
}
