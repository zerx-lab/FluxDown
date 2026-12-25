/** 屋子本体:给 GLB 里的静态网格挂上烘焙材质,把会动的部件(椅面、窗帘、屏幕)拣出来。 */
import { BufferAttribute, Group, Mesh, MeshBasicMaterial, MeshStandardMaterial, type BufferGeometry, type Object3D } from "three";
import type { Assets, TileName } from "./assets";
import { baked, lit, tiled, type Shared, type TileLook } from "./shading";
import { POT } from "./space";

const TILES: Partial<Record<string, TileLook>> = {
  wall: { scale: 0.55, tint: [0.75, 0.82, 0.95], roughness: [0.55, 1], relief: 0.8 },
  concrete: { scale: 0.42, tint: [0.42, 0.43, 0.46], roughness: [0.5, 1], relief: 1 },
  floor: { scale: 0.62, tint: [0.36, 0.27, 0.22], roughness: [0.18, 0.8], relief: 0.8 },
  ceil: { scale: 0.5, tint: [0.85, 0.85, 0.9], roughness: [0.7, 1], relief: 0.5 },
  walnut: { scale: 0.8, tint: [0.62, 0.5, 0.42], roughness: [0.25, 0.75], relief: 0.6, turn: Math.PI / 2 },
  rug: { scale: 1.6, tint: [0.16, 0.18, 0.22], roughness: [0.8, 1], relief: 1.4 },
  mesh: { scale: 5, tint: [0.09, 0.1, 0.12], roughness: [0.7, 1], relief: 1 },
  mat: { scale: 3, tint: [0.1, 0.11, 0.13], roughness: [0.8, 1], relief: 0.5 },
};

export interface Interior {
  root: Object3D;
  chair: Object3D;
  curtains: Mesh[];
  screens: { main: Mesh; side: Mesh };
  /** 相框里的画心 */
  print: Mesh;
  /** 植物:可以被拂动 */
  leaves: Mesh[];
}

const source = (mesh: Mesh) => mesh.material as MeshStandardMaterial;

/** 压缩后的坐标是量化整数,真实尺寸在节点变换里:还原成以米为单位的世界坐标,顶点动画才对得上。 */
export function inMetres(mesh: Mesh): BufferGeometry {
  const geometry = mesh.geometry.clone();
  for (const name of ["position", "normal"] as const) {
    const attribute = geometry.getAttribute(name);
    const values = new Float32Array(attribute.count * 3);
    for (let i = 0; i < attribute.count; i++) values.set([attribute.getX(i), attribute.getY(i), attribute.getZ(i)], i * 3);
    geometry.setAttribute(name, new BufferAttribute(values, 3));
  }
  return geometry.applyMatrix4(mesh.matrixWorld);
}

/** 一层层往上找,确定网格属于哪个部件。 */
function partOf(mesh: Object3D, root: Object3D): string {
  let node: Object3D = mesh;
  while (node.parent && node.parent !== root) node = node.parent;
  return node.name;
}

/** `sway`:植物被拂动的幅度;`wet` 与 `thirst` 由浇水驱动(见 watering.ts) */
export function buildInterior(assets: Assets, shared: Shared, sway: { value: number }, { wet, thirst }: Record<"wet" | "thirst", { value: number }>): Interior {
  const root = assets.room.scene;
  const found = new Map<string, Mesh>();
  const curtains: Mesh[] = [];
  const leaves: Mesh[] = [];
  const cache = new Map<string, MeshStandardMaterial>();
  const surface = (name: string, base: MeshStandardMaterial): { material: MeshStandardMaterial; roughness?: readonly [number, number] } => {
    const look = TILES[name];
    return look ? { material: tiled(assets.tiles[name as TileName], look), roughness: look.roughness } : { material: base };
  };
  let print: Mesh | null = null;

  root.updateMatrixWorld(true);
  const meshes: Mesh[] = [];
  root.traverse((object) => {
    if (object instanceof Mesh) meshes.push(object);
  });
  for (const object of meshes) {
    const part = partOf(object, root);
    const base = source(object);
    const { name } = base;
    if (part.startsWith("curtain_") || part === "plant" || part === "succulent" || name.startsWith("key")) {
      object.geometry = inMetres(object);
      root.add(object);
      object.position.set(0, 0, 0);
      object.quaternion.identity();
      object.scale.set(1, 1, 1);
    }
    object.name = part;
    if (part === "shell" || part === "furn") {
      const geometry = object.geometry as BufferGeometry;
      const keys = geometry.getAttribute("uv2");
      if (keys) {
        geometry.setAttribute("aKey", keys);
        geometry.deleteAttribute("uv2");
      }
      const id = `${part}:${name}`;
      let material = cache.get(id);
      if (!material) {
        material = baked(surface(name, base).material, assets.atlases[part], shared, Boolean(keys));
        cache.set(id, material);
      }
      object.material = material;
      object.receiveShadow = true;
      if (name === "hanging_picture_frame_01_artwork") print = object;
      if (name === "desk_lamp_arm_01_light") object.material = lit(new MeshStandardMaterial({ color: 0x2a2622 }), shared, { key: "lamp", fragmentPars: "uniform vec3 uLamp;", emissive: "totalEmissiveRadiance = uLamp * 9.0;" });
      // 相框与钟面的玻璃:只留一层反光
      if (name.endsWith("_glass")) {
        material.transparent = true;
        material.opacity = 0.08;
        material.depthWrite = false;
      }
      continue;
    }
    if (part.startsWith("curtain_")) {
      curtains.push(object);
      continue;
    }
    if (part.startsWith("screen_")) {
      object.material = new MeshBasicMaterial({ color: 0 });
      found.set(part, object);
      continue;
    }
    const { material, roughness } = surface(name, base);
    const leafy = part === "plant" || part === "succulent";
    if (part === "pendant" && name.includes("glo")) {
      // 灯泡与灯罩内壁随吊灯亮起
      lit(material, shared, { key: "bulb", fragmentPars: "uniform vec3 uPendant;", emissive: "totalEmissiveRadiance = uPendant * 5.0;" });
    } else if (leafy) {
      leaves.push(object);
      const potted = part === "plant";
      lit(material, shared, {
        key: part,
        shade: [0.5, 0.75, 0.9], rim: 0.2,
        uniforms: potted ? { uBrush: sway, uWet: wet, uThirst: thirst } : { uBrush: sway },
        vertexPars: `uniform float uBrush, uTime${potted ? ", uThirst" : ""};`,
        fragmentPars: potted ? "uniform float uWet;" : undefined,
        // 水从中间往盆沿洇开;高度卡在土面上下,盆沿下面收窄的外壁不会跟着变深
        color: potted
          ? `if (vWorld.y > ${(POT.soil - 0.008).toFixed(3)} && vWorld.y < ${(POT.soil + 0.02).toFixed(3)}) {
              float reach = distance(vWorld.xz, vec2(${POT.x.toFixed(3)}, ${POT.z.toFixed(3)})) / ${POT.r.toFixed(3)};
              diffuseColor.rgb *= 1.0 - 0.62 * step(reach, 1.0) * smoothstep(reach - 0.25, reach + 0.05, uWet * 1.3 - 0.05);
            }`
          : undefined,
        // 叶子越高晃得越厉害
        vertexBody: `float lift = clamp((transformed.y - 0.86) * 2.2, 0.0, 1.0);
          // 平时微微晃;被碰时整株顺着一个方向弯,各片叶子略有先后
          transformed.xz += lift * lift * (0.005 * vec2(sin(uTime * 1.1 + transformed.y * 9.0), cos(uTime * 0.9 + transformed.x * 11.0)) + uBrush * 0.032 * vec2(1.0, 0.45) * (0.85 + 0.15 * sin(transformed.y * 14.0)));${
            potted
              ? `
          // 缺水时离主干越远垂得越低
          vec2 arm = transformed.xz - vec2(${POT.x.toFixed(3)}, ${POT.z.toFixed(3)});
          transformed.y -= uThirst * lift * min(dot(arm, arm) * 2.2, 0.06);`
              : ""
          }`,
      });
    } else {
      lit(material, shared, { key: `part:${roughness?.join() ?? ""}`, roughness });
    }
    object.material = material;
    object.castShadow = part === "chair";
    object.receiveShadow = part !== "pendant";
  }

  const chair = root.getObjectByName("chair");
  const main = found.get("screen_main");
  const side = found.get("screen_side");
  if (!chair || !main || !side || !print || curtains.length !== 2) throw new Error("room model is missing parts");
  let node: Object3D = chair;
  while (node.parent && node.parent !== root) node = node.parent;
  // 压缩量化把网格的还原变换写在节点上,转椅子要在外面再套一层
  const pivot = new Group();
  root.add(pivot);
  pivot.add(node);
  return { root, chair: pivot, curtains, screens: { main, side }, print, leaves };
}
