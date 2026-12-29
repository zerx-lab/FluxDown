/**
 * 后期:HDR 场景 → 辉光 → 景深 → 墨线 → 色调映射与暗角。
 * 只有一条固定链路,没有通用合成器:辉光是逐级降采样再升采样,景深在半分辨率上算。
 */
import {
  DepthTexture,
  HalfFloatType,
  LinearFilter,
  Mesh,
  OrthographicCamera,
  PlaneGeometry,
  ShaderChunk,
  ShaderMaterial,
  Vector2,
  WebGLRenderTarget,
  type IUniform,
  type PerspectiveCamera,
  type Scene,
  type WebGLRenderer,
} from "three";

const LEVELS = 5;
const VERTEX = "varying vec2 vUv; void main() { vUv = uv; gl_Position = vec4(position.xy, 0.0, 1.0); }";

const DOWN = /* glsl */ `
  uniform sampler2D uFrom; uniform vec2 uTexel; uniform float uFirst; varying vec2 vUv;
  vec3 tap(vec2 o) {
    vec3 c = texture2D(uFrom, vUv + o * uTexel).rgb;
    // 首级压住单个过亮像素,避免闪烁
    return uFirst > 0.5 ? c / (1.0 + max(c.r, max(c.g, c.b))) : c;
  }
  void main() {
    vec3 c = tap(vec2(0.0)) * 4.0 + tap(vec2(-1.0, -1.0)) + tap(vec2(1.0, -1.0)) + tap(vec2(-1.0, 1.0)) + tap(vec2(1.0, 1.0));
    c /= 8.0;
    c = uFirst > 0.5 ? c / max(1.0 - max(c.r, max(c.g, c.b)), 0.02) : c;
    // 半精度下偶发的非数会被逐级放大成黑块
    gl_FragColor = vec4(any(isnan(c)) ? vec3(0.0) : c, 1.0);
  }`;

const UP = /* glsl */ `
  uniform sampler2D uFrom, uBase; uniform vec2 uTexel; uniform float uMix; varying vec2 vUv;
  void main() {
    vec3 c = texture2D(uFrom, vUv).rgb * 4.0;
    for (int i = 0; i < 4; i++) {
      vec2 d = i == 0 ? vec2(1.0, 0.0) : i == 1 ? vec2(-1.0, 0.0) : i == 2 ? vec2(0.0, 1.0) : vec2(0.0, -1.0);
      c += texture2D(uFrom, vUv + d * uTexel).rgb * 2.0;
      vec2 e = i == 0 ? vec2(1.0) : i == 1 ? vec2(-1.0) : i == 2 ? vec2(1.0, -1.0) : vec2(-1.0, 1.0);
      c += texture2D(uFrom, vUv + e * uTexel).rgb;
    }
    gl_FragColor = vec4(mix(texture2D(uBase, vUv).rgb, c / 16.0, uMix), 1.0);
  }`;

const COC = /* glsl */ `
  uniform sampler2D uDepth; uniform vec2 uRange; uniform float uFocus, uAperture;
  float distanceAt(vec2 uv) {
    float z = texture2D(uDepth, uv).r * 2.0 - 1.0;
    return 2.0 * uRange.x * uRange.y / (uRange.y + uRange.x - z * (uRange.y - uRange.x));
  }
  /** 弥散圆半径,单位为画面高度;前景为负 */
  float blurAt(vec2 uv) { float d = distanceAt(uv); return clamp(uAperture * (d - uFocus) / d, -0.011, 0.014); }
`;

const BOKEH = /* glsl */ `
  uniform sampler2D uFrom; uniform float uAspect; varying vec2 vUv;
  ${COC}
  void main() {
    float own = abs(blurAt(vUv));
    vec3 sum = texture2D(uFrom, vUv).rgb;
    float weight = 1.0;
    float turn = fract(sin(dot(gl_FragCoord.xy, vec2(12.9898, 78.233))) * 43758.5453) * 0.6;
    for (int i = 1; i <= 36; i++) {
      float r = sqrt(float(i) / 36.0);
      float a = float(i) * 2.39996 + turn;
      float radius = 0.014 * r;
      vec2 uv = vUv + vec2(cos(a) / uAspect, sin(a)) * radius;
      float theirs = blurAt(uv);
      // 只收「自己的弥散圆够得着这里」的样本;背景不会糊到清晰的前景上
      float reach = min(abs(theirs), theirs > 0.0 ? max(own, 0.0) : 1.0);
      float w = smoothstep(radius - 0.0016, radius, reach);
      sum += texture2D(uFrom, uv).rgb * w;
      weight += w;
    }
    gl_FragColor = vec4(sum / weight, 1.0);
  }`;

const COMPOSITE = /* glsl */ `
  uniform sampler2D uScene, uBloom, uBokeh;
  uniform float uTime, uAspect, uFade, uInk;
  uniform vec2 uTexel;
  varying vec2 vUv;
  ${COC}
  ${ShaderChunk.tonemapping_pars_fragment}
  float noise(vec2 p) { return fract(sin(dot(p, vec2(12.9898, 78.233))) * 43758.5453); }
  /**
   * 墨线:深度缓冲的值与 1/距离 成线性,平面上二阶差分恒为零,
   * 所以只有轮廓与折角会冒出来,不需要法线缓冲。
   */
  float ink(vec2 uv, float width) {
    vec2 px = uTexel * width;
    float z = texture2D(uDepth, uv).r;
    float a = texture2D(uDepth, uv + vec2(px.x, 0.0)).r + texture2D(uDepth, uv - vec2(px.x, 0.0)).r - 2.0 * z;
    float b = texture2D(uDepth, uv + vec2(0.0, px.y)).r + texture2D(uDepth, uv - vec2(0.0, px.y)).r - 2.0 * z;
    float bend = max(abs(a), abs(b)) / uRange.x * distanceAt(uv);
    return smoothstep(0.006, 0.022, bend);
  }
  void main() {
    vec2 fromCenter = vUv - 0.5;
    float edge = dot(fromCenter, fromCenter);
    vec3 c = texture2D(uScene, vUv).rgb;
    if (uAperture > 0.0) {
      float blur = abs(blurAt(vUv));
      c = mix(c, texture2D(uBokeh, vUv).rgb, smoothstep(0.0006, 0.0032, blur));
    }
    float near = smoothstep(9.0, 2.0, distanceAt(vUv));
    c = mix(c, c * vec3(0.05, 0.05, 0.1), ink(vUv, uInk) * mix(0.55, 0.92, near));
    c = mix(c, texture2D(uBloom, vUv).rgb, 0.1);
    c *= mix(1.0, 0.7, smoothstep(0.1, 0.62, edge * 1.25));
    // 保住色相与饱和:赛璐珞的颜色不能发灰
    c = NeutralToneMapping(c);
    float grey = dot(c, vec3(0.2126, 0.7152, 0.0722));
    // 暗部染一层靛蓝,而不是死黑
    c = max(mix(vec3(grey), c, 1.22), 0.0) + vec3(0.006, 0.007, 0.02) * (1.0 - grey);
    c = mix(c * 12.92, 1.055 * pow(max(c, 0.0031308), vec3(1.0 / 2.4)) - 0.055, step(0.0031308, c));
    float n = noise(gl_FragCoord.xy + fract(uTime * 7.0) * 61.0) - 0.5;
    c += n / 255.0;
    gl_FragColor = vec4(c * uFade, 1.0);
  }`;

export class Post {
  /** 景深:焦距(米)与光圈,0 = 关闭 */
  focus = 3;
  aperture = 0;
  /** 0 = 全黑,1 = 正常 */
  fade = 1;
  /** 曝光倍数 */
  gain = 1;
  private readonly scene: WebGLRenderTarget;
  private readonly bokeh: WebGLRenderTarget;
  private readonly chain: WebGLRenderTarget[] = [];
  private readonly lift: WebGLRenderTarget[] = [];
  private readonly down: ShaderMaterial;
  private readonly up: ShaderMaterial;
  private readonly blur: ShaderMaterial;
  private readonly composite: ShaderMaterial;
  private readonly quad = new Mesh(new PlaneGeometry(2, 2));
  private readonly camera = new OrthographicCamera();

  constructor(
    private readonly renderer: WebGLRenderer,
    samples: number,
    private readonly exposure: number,
  ) {
    const target = (depth: boolean) => new WebGLRenderTarget(2, 2, { type: HalfFloatType, depthBuffer: depth, minFilter: LinearFilter, magFilter: LinearFilter, samples: depth ? samples : 0 });
    this.scene = target(true);
    this.scene.depthTexture = new DepthTexture(2, 2);
    this.bokeh = target(false);
    for (let i = 0; i < LEVELS; i++) this.chain.push(target(false));
    for (let i = 0; i < LEVELS - 1; i++) this.lift.push(target(false));

    const material = (fragmentShader: string, uniforms: Record<string, IUniform>) => new ShaderMaterial({ vertexShader: VERTEX, fragmentShader, uniforms, depthTest: false, depthWrite: false, toneMapped: false });
    this.down = material(DOWN, { uFrom: { value: null }, uTexel: { value: new Vector2() }, uFirst: { value: 0 } });
    this.up = material(UP, { uFrom: { value: null }, uBase: { value: null }, uTexel: { value: new Vector2() }, uMix: { value: 0.62 } });
    const lens = { uDepth: { value: this.scene.depthTexture }, uRange: { value: new Vector2() }, uFocus: { value: 3 }, uAperture: { value: 0 }, uAspect: { value: 1 } };
    this.blur = material(BOKEH, { ...lens, uFrom: { value: null } });
    this.composite = material(COMPOSITE, {
      ...lens,
      uScene: { value: this.scene.texture },
      uBloom: { value: this.lift[0].texture },
      uBokeh: { value: this.bokeh.texture },
      uTime: { value: 0 },
      uInk: { value: 1 },
      uFade: { value: 1 },
      uTexel: { value: new Vector2() },
      toneMappingExposure: { value: exposure },
    });
    this.quad.frustumCulled = false;
  }

  setSize(width: number, height: number): void {
    this.scene.setSize(width, height);
    let w = width;
    let h = height;
    this.bokeh.setSize(Math.max(1, w >> 1), Math.max(1, h >> 1));
    for (let i = 0; i < LEVELS; i++) {
      w = Math.max(1, w >> 1);
      h = Math.max(1, h >> 1);
      this.chain[i].setSize(w, h);
      this.lift[i]?.setSize(w, h);
    }
    this.composite.uniforms.uAspect.value = width / height;
    this.composite.uniforms.uTexel.value.set(1 / width, 1 / height);
    // 线宽随画面高度走:任何分辨率下看起来一样粗
    this.composite.uniforms.uInk.value = Math.max(1, height / 1000);
  }

  render(scene: Scene, camera: PerspectiveCamera, time: number): void {
    const { renderer } = this;
    renderer.setRenderTarget(this.scene);
    renderer.render(scene, camera);

    let from = this.scene;
    for (let i = 0; i < LEVELS; i++) {
      const { uFrom, uTexel, uFirst } = this.down.uniforms;
      uFrom.value = from.texture;
      uTexel.value.set(1 / from.width, 1 / from.height);
      uFirst.value = i === 0 ? 1 : 0;
      this.pass(this.down, this.chain[i]);
      from = this.chain[i];
    }
    for (let i = LEVELS - 2; i >= 0; i--) {
      const { uFrom, uBase, uTexel } = this.up.uniforms;
      uFrom.value = from.texture;
      uBase.value = this.chain[i].texture;
      uTexel.value.set(1 / from.width, 1 / from.height);
      this.pass(this.up, this.lift[i]);
      from = this.lift[i];
    }

    const { uniforms } = this.composite;
    uniforms.uRange.value.set(camera.near, camera.far);
    uniforms.uFocus.value = this.focus;
    uniforms.uAperture.value = this.aperture;
    uniforms.uTime.value = time;
    uniforms.uFade.value = this.fade;
    uniforms.toneMappingExposure.value = this.exposure * this.gain;
    if (this.aperture > 0) {
      this.blur.uniforms.uFrom.value = this.chain[0].texture;
      this.pass(this.blur, this.bokeh);
    }
    this.pass(this.composite, null);
  }

  private pass(material: ShaderMaterial, target: WebGLRenderTarget | null): void {
    this.quad.material = material;
    this.renderer.setRenderTarget(target);
    this.renderer.render(this.quad, this.camera);
  }

  dispose(): void {
    for (const target of [this.scene, this.bokeh, ...this.chain, ...this.lift]) target.dispose();
    this.scene.depthTexture?.dispose();
    for (const material of [this.down, this.up, this.blur, this.composite]) material.dispose();
    this.quad.geometry.dispose();
  }
}
