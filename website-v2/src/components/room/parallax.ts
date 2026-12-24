/**
 * 首页分区的 2.5D 视差:一张场景截图加一张深度图,随指针与滚动错开前后景。
 * 不加载 3D 引擎;不支持 WebGL 或减少动态效果时保持静态图。
 */
const VERTEX = "attribute vec2 p; varying vec2 v; void main() { v = p * 0.5 + 0.5; gl_Position = vec4(p, 0.0, 1.0); }";
const FRAGMENT = `
  precision highp float;
  varying vec2 v;
  uniform sampler2D uImage, uDepth;
  uniform vec2 uShift, uCover;
  void main() {
    // 与 object-fit: cover 同样裁切,四周多留一点供错位
    vec2 uv = (vec2(v.x, 1.0 - v.y) - 0.5) * uCover * 0.955 + 0.5;
    vec2 at = uv;
    // 逐步逼近:前景边缘不会被拉丝
    for (int i = 0; i < 10; i++) at = uv + uShift * (texture2D(uDepth, at).r - 0.3);
    gl_FragColor = vec4(texture2D(uImage, at).rgb, 1.0);
  }`;

const REACH = 0.03;

function compile(gl: WebGLRenderingContext, type: number, source: string): WebGLShader {
  const shader = gl.createShader(type);
  if (!shader) throw new Error("shader unavailable");
  gl.shaderSource(shader, source);
  gl.compileShader(shader);
  return shader;
}

async function texture(gl: WebGLRenderingContext, unit: number, url: string): Promise<{ width: number; height: number }> {
  const image = new Image();
  image.src = url;
  await image.decode();
  gl.activeTexture(gl.TEXTURE0 + unit);
  gl.bindTexture(gl.TEXTURE_2D, gl.createTexture());
  for (const axis of [gl.TEXTURE_WRAP_S, gl.TEXTURE_WRAP_T]) gl.texParameteri(gl.TEXTURE_2D, axis, gl.CLAMP_TO_EDGE);
  for (const filter of [gl.TEXTURE_MIN_FILTER, gl.TEXTURE_MAG_FILTER]) gl.texParameteri(gl.TEXTURE_2D, filter, gl.LINEAR);
  gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGB, gl.RGB, gl.UNSIGNED_BYTE, image);
  return { width: image.naturalWidth, height: image.naturalHeight };
}

export async function mountParallax(host: HTMLElement, canvas: HTMLCanvasElement, image: string, depth: string): Promise<void> {
  if (window.matchMedia("(prefers-reduced-motion: reduce)").matches) return;
  const gl = canvas.getContext("webgl", { alpha: false, antialias: false, depth: false });
  if (!gl) return;
  const program = gl.createProgram();
  if (!program) return;
  gl.attachShader(program, compile(gl, gl.VERTEX_SHADER, VERTEX));
  gl.attachShader(program, compile(gl, gl.FRAGMENT_SHADER, FRAGMENT));
  gl.linkProgram(program);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) return;
  gl.useProgram(program);
  const [size] = await Promise.all([texture(gl, 0, image), texture(gl, 1, depth)]);
  gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
  gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
  gl.enableVertexAttribArray(0);
  gl.bindAttribLocation(program, 0, "p");
  const slot = gl.getAttribLocation(program, "p");
  gl.enableVertexAttribArray(slot);
  gl.vertexAttribPointer(slot, 2, gl.FLOAT, false, 0, 0);
  gl.uniform1i(gl.getUniformLocation(program, "uImage"), 0);
  gl.uniform1i(gl.getUniformLocation(program, "uDepth"), 1);
  const uShift = gl.getUniformLocation(program, "uShift");
  const uCover = gl.getUniformLocation(program, "uCover");

  const goal = { x: 0, y: 0 };
  const now = { x: 0, y: 0 };
  let visible = false;
  let handle = 0;
  let last = 0;
  const resize = () => {
    const ratio = Math.min(2, window.devicePixelRatio || 1);
    canvas.width = Math.round(canvas.clientWidth * ratio);
    canvas.height = Math.round(canvas.clientHeight * ratio);
    gl.viewport(0, 0, canvas.width, canvas.height);
    const frame = canvas.width / Math.max(1, canvas.height);
    const picture = size.width / size.height;
    gl.uniform2f(uCover, Math.min(1, frame / picture), Math.min(1, picture / frame));
  };
  const draw = (time: number) => {
    handle = 0;
    const rect = host.getBoundingClientRect();
    const scroll = (rect.top + rect.height / 2 - innerHeight / 2) / innerHeight;
    // 按时间趋近:高刷新率屏幕上跟手速度一样;停帧恢复后的第一帧间隔可能极大
    const ease = 1 - Math.exp(-Math.min(0.05, (time - last) / 1000) * 3.7);
    last = time;
    now.x += (goal.x - now.x) * ease;
    now.y += (goal.y - now.y) * ease;
    // 没人动时也有一点呼吸般的漂移
    gl.uniform2f(uShift, (now.x + Math.sin(time * 0.00035) * 0.28) * REACH, (now.y - scroll * 0.7 + Math.cos(time * 0.00027) * 0.16) * REACH * 0.7);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
    canvas.dataset.ready = "";
    schedule();
  };
  const schedule = () => {
    if (handle === 0 && visible && !document.hidden && !gl.isContextLost()) handle = requestAnimationFrame(draw);
  };
  // 显存被系统收走后画布是空的:停画,露出底下的静态图
  canvas.addEventListener("webglcontextlost", () => {
    cancelAnimationFrame(handle);
    delete canvas.dataset.ready;
  });
  resize();
  new ResizeObserver(resize).observe(canvas);
  host.addEventListener("pointermove", (event) => {
    const rect = host.getBoundingClientRect();
    goal.x = ((event.clientX - rect.left) / rect.width) * 2 - 1;
    goal.y = ((event.clientY - rect.top) / rect.height) * 2 - 1;
  });
  host.addEventListener("pointerleave", () => Object.assign(goal, { x: 0, y: 0 }));
  document.addEventListener("visibilitychange", schedule);
  new IntersectionObserver(([entry]) => {
    visible = entry.isIntersecting;
    schedule();
  }).observe(host);
}
