/**
 * 让 MAIN world 钩子的包装函数看起来像原生函数：`Function.prototype.toString` 对包装函数返回被包装原函数的
 * 文本（`function fetch() { [native code] }`），`name` / `length` 与原函数一致。
 *
 * 部分站点的安全 SDK / 解密脚本会检查 fetch、XHR、TypedArray 等原生方法有没有被替换，检测到就走异常分支
 * （央视 h5e 故意花屏，#1318 淘宝旺旺网页版整页冻结）。这只降低被这类检测命中的概率，不保证：
 * 包装函数仍有 `prototype` 属性、调用栈里仍有本脚本的帧。确定冲突的站点用 hooks 规则整站不装钩子。
 */

/** 包装函数 → 被包装的原函数（toString 改由原函数作答）。 */
const masked = new WeakMap<object, unknown>();
let toStringPatched = false;

/** 登记 `fake` 冒充 `orig`；首次调用时顺带替换 `Function.prototype.toString`（它自己也冒充原生）。 */
export function maskAsNative(fake: unknown, orig: unknown): void {
  if (typeof fake !== "function" || typeof orig !== "function") return;
  masked.set(fake, orig);
  copyMeta(fake, orig, "name");
  copyMeta(fake, orig, "length");
  patchToString();
}

function copyMeta(fake: object, orig: object, key: "name" | "length"): void {
  try {
    const d = Object.getOwnPropertyDescriptor(orig, key);
    if (d) Object.defineProperty(fake, key, d);
  } catch {
    /* 属性不可改：保留包装函数自己的 */
  }
}

function patchToString(): void {
  if (toStringPatched) return;
  toStringPatched = true;
  try {
    const proto = Function.prototype;
    const d = Object.getOwnPropertyDescriptor(proto, "toString");
    const nativeToString = d?.value;
    if (typeof nativeToString !== "function" || !d?.writable) return;
    // 方法简写没有 prototype、不可 new，与原生方法一致
    const shim = {
      toString(this: unknown): string {
        const target = (typeof this === "function" && masked.get(this)) || this;
        return Reflect.apply(nativeToString, target, []) as string;
      },
    }.toString;
    masked.set(shim, nativeToString);
    copyMeta(shim, nativeToString, "name");
    copyMeta(shim, nativeToString, "length");
    Object.defineProperty(proto, "toString", { ...d, value: shim });
  } catch {
    /* 原型被冻结：放弃伪装 */
  }
}
