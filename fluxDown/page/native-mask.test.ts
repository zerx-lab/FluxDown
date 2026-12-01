import { describe, expect, test } from "bun:test";
import { maskAsNative } from "./native-mask";

describe("maskAsNative", () => {
  test("包装函数的 toString / name / length 与被包装的原生函数一致", () => {
    const orig = Uint8Array.prototype.set;
    const fake = function (this: Uint8Array, ...args: unknown[]) {
      return Reflect.apply(orig, this, args);
    };
    maskAsNative(fake, orig);
    expect(Function.prototype.toString.call(fake)).toBe(Function.prototype.toString.call(orig));
    expect(String(fake)).toContain("[native code]");
    expect(fake.name).toBe("set");
    expect(fake.length).toBe(orig.length);
  });

  test("替换后的 toString 自己也像原生，未登记的函数照旧返回源码", () => {
    maskAsNative(function a() {}, Math.max);
    expect(Function.prototype.toString.call(Function.prototype.toString)).toContain("[native code]");
    function plain() {
      return 1;
    }
    expect(String(plain)).toContain("return 1");
    expect(() => Function.prototype.toString.call({})).toThrow(TypeError);
  });
});
