/**
 * WebGL2 绘制:一次画猫,引导打开时再画一次景,总共两三次 draw call。
 * 首页不为一只猫加载 three.js;两处粒子都是点精灵,没有贴图与后处理。
 */
import { STRIDE } from "./cat-format";
import type { CatData, CatPose } from "./cat-pose";
import { CITY_PARTICLES, SCENERY_FLOATS, SCENERY_PARTICLES, createScenery, writeCity, type Day } from "./scenery";
import { CAT_VERTEX, FRAGMENT, SCENERY_VERTEX } from "./shaders";

export const TRAIL = 16;

type Spot = readonly [x: number, y: number, scale: number];

/** 一帧的全部输入;坐标是视口像素 */
export interface Frame {
  time: number;
  /** 画布左上角 */
  origin: readonly [number, number];
  accent: readonly [number, number, number];
  /** 指针位置与推开粒子的力度(0..1) */
  pointer: Spot;
  /** 0 = 浅色页面上的墨色,1 = 暗处发光 */
  night: number;
  /** 新年主题的红金毛色 */
  festive: boolean;
  from: Spot;
  to: Spot;
  flight: number;
  /** 出现与消失时的散开程度 */
  scatter: number;
  fade: number;
  heading: number;
  look: readonly [yaw: number, pitch: number];
  lid: number;
  hover: number;
  trail: Float32Array;
  /** 引导画面;不画时为 `null` */
  scenery: {
    places: readonly [Spot, Spot];
    spin: readonly [number, number];
    focus: readonly [number, number];
    dive: readonly [number, number];
    assemble: number;
    grow: number;
  } | null;
}

interface Program {
  handle: WebGLProgram;
  at: (name: string) => WebGLUniformLocation | null;
}

export class Renderer {
  private readonly cat: Program;
  private readonly scenery: Program;
  private readonly catArray: WebGLVertexArrayObject;
  private readonly sceneryArray: WebGLVertexArrayObject;
  private readonly sceneryBuffer: WebGLBuffer;
  private readonly sceneryData: Float32Array<ArrayBuffer>;
  private width = 1;
  private height = 1;
  private dpr = 1;

  /** `density`:画多少比例的身体粒子(低配设备与小尺寸) */
  constructor(
    private readonly gl: WebGL2RenderingContext,
    private readonly data: CatData,
    private readonly density: number,
  ) {
    this.cat = this.program(CAT_VERTEX(data.joints));
    this.scenery = this.program(SCENERY_VERTEX);

    this.catArray = gl.createVertexArray();
    gl.bindVertexArray(this.catArray);
    gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
    gl.bufferData(gl.ARRAY_BUFFER, data.vertices, gl.STATIC_DRAW);
    for (let i = 0; i < 6; i++) gl.enableVertexAttribArray(i);
    gl.vertexAttribPointer(0, 3, gl.SHORT, false, STRIDE, 0);
    gl.vertexAttribPointer(1, 3, gl.BYTE, true, STRIDE, 6);
    gl.vertexAttribIPointer(2, 2, gl.UNSIGNED_BYTE, STRIDE, 9);
    gl.vertexAttribPointer(3, 2, gl.UNSIGNED_BYTE, true, STRIDE, 11);
    gl.vertexAttribIPointer(4, 1, gl.UNSIGNED_BYTE, STRIDE, 13);
    gl.vertexAttribPointer(5, 2, gl.UNSIGNED_BYTE, true, STRIDE, 14);

    this.sceneryData = createScenery([]);
    this.sceneryArray = gl.createVertexArray();
    this.sceneryBuffer = gl.createBuffer();
    gl.bindVertexArray(this.sceneryArray);
    gl.bindBuffer(gl.ARRAY_BUFFER, this.sceneryBuffer);
    gl.bufferData(gl.ARRAY_BUFFER, this.sceneryData, gl.DYNAMIC_DRAW);
    for (let i = 0; i < 3; i++) {
      gl.enableVertexAttribArray(i);
      gl.vertexAttribPointer(i, 3, gl.FLOAT, false, SCENERY_FLOATS * 4, i * 12);
    }
    gl.bindVertexArray(null);

    gl.enable(gl.BLEND);
    gl.blendFunc(gl.ONE, gl.ONE_MINUS_SRC_ALPHA);
    gl.clearColor(0, 0, 0, 0);
  }

  resize(width: number, height: number, dpr: number): void {
    const { gl } = this;
    this.width = width;
    this.height = height;
    this.dpr = dpr;
    gl.canvas.width = Math.round(width * dpr);
    gl.canvas.height = Math.round(height * dpr);
    gl.viewport(0, 0, gl.canvas.width, gl.canvas.height);
  }

  /** 换上真实的提交数据。 */
  setDays(days: readonly Day[]): void {
    const { gl } = this;
    writeCity(this.sceneryData, days);
    gl.bindBuffer(gl.ARRAY_BUFFER, this.sceneryBuffer);
    gl.bufferSubData(gl.ARRAY_BUFFER, 0, this.sceneryData, 0, CITY_PARTICLES * SCENERY_FLOATS);
  }

  draw(frame: Frame, pose: CatPose): void {
    const { gl, data } = this;
    gl.clear(gl.COLOR_BUFFER_BIT);
    if (frame.scenery) this.drawScenery(frame, frame.scenery);

    const { handle, at } = this.cat;
    gl.useProgram(handle);
    this.common(this.cat, frame);
    gl.uniform4fv(at("uBones"), pose.bones);
    gl.uniform3fv(at("uPivot"), pose.pivot);
    gl.uniform2f(at("uLook"), ...frame.look);
    gl.uniform1f(at("uLid"), frame.lid);
    gl.uniform3f(at("uFrom"), ...frame.from);
    gl.uniform3f(at("uTo"), ...frame.to);
    gl.uniform1f(at("uFlight"), frame.flight);
    gl.uniform1f(at("uScatter"), frame.scatter);
    gl.uniform1f(at("uHeading"), frame.heading);
    gl.uniform1f(at("uHover"), frame.hover);
    gl.uniform1f(at("uNight"), frame.night);
    gl.uniform1f(at("uFestive"), frame.festive ? 1 : 0);
    gl.uniform1f(at("uFade"), frame.fade);
    gl.uniform2fv(at("uTrail"), frame.trail);
    gl.bindVertexArray(this.catArray);
    gl.drawArrays(gl.POINTS, 0, Math.round(data.body * this.density));
    gl.drawArrays(gl.POINTS, data.body, data.face);
  }

  private drawScenery(frame: Frame, scenery: NonNullable<Frame["scenery"]>): void {
    const { gl } = this;
    const { handle, at } = this.scenery;
    gl.useProgram(handle);
    this.common(this.scenery, frame);
    gl.uniform3f(at("uFrom"), ...frame.from);
    gl.uniform2f(at("uPerch"), frame.to[0], frame.to[1] - frame.to[2] * 0.3);
    gl.uniform3fv(at("uPlace"), scenery.places.flat());
    gl.uniform2f(at("uSpin"), ...scenery.spin);
    gl.uniform2f(at("uFocus"), ...scenery.focus);
    gl.uniform2f(at("uDive"), ...scenery.dive);
    gl.uniform1f(at("uAssemble"), scenery.assemble);
    gl.uniform1f(at("uGrow"), scenery.grow);
    gl.bindVertexArray(this.sceneryArray);
    gl.drawArrays(gl.POINTS, 0, SCENERY_PARTICLES);
  }

  private common({ at }: Program, frame: Frame): void {
    const { gl } = this;
    gl.uniform2f(at("uView"), this.width, this.height);
    gl.uniform2f(at("uOrigin"), ...frame.origin);
    gl.uniform1f(at("uDpr"), this.dpr);
    gl.uniform1f(at("uTime"), frame.time);
    gl.uniform3f(at("uAccent"), ...frame.accent);
    gl.uniform3f(at("uPointer"), ...frame.pointer);
  }

  private program(vertex: string): Program {
    const { gl } = this;
    const handle = gl.createProgram();
    for (const [type, source] of [
      [gl.VERTEX_SHADER, vertex],
      [gl.FRAGMENT_SHADER, FRAGMENT],
    ] as const) {
      const shader = gl.createShader(type);
      if (!shader) throw new Error("WebGL context lost");
      gl.shaderSource(shader, source);
      gl.compileShader(shader);
      if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) throw new Error(gl.getShaderInfoLog(shader) ?? "shader failed to compile");
      gl.attachShader(handle, shader);
      gl.deleteShader(shader);
    }
    gl.linkProgram(handle);
    if (!gl.getProgramParameter(handle, gl.LINK_STATUS)) throw new Error(gl.getProgramInfoLog(handle) ?? "program failed to link");
    const locations = new Map<string, WebGLUniformLocation | null>();
    const at = (name: string) => {
      let location = locations.get(name);
      if (location === undefined) {
        location = gl.getUniformLocation(handle, name);
        locations.set(name, location);
      }
      return location;
    };
    return { handle, at };
  }
}
