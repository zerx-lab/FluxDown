// 向量由 `shasum -a 256` 生成；块边界（55 / 56 / 63 / 64 / 65 字节）与多块输入覆盖填充分支。
import { describe, expect, test } from 'bun:test'
import { sha256Hex } from './sha256'

const VECTORS: readonly [string, string][] = [
  ['', 'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855'],
  ['abc', 'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad'],
  ['alice@bili', '289a396bc2e2a53be05e62966e6ff69c8d12182ff5c7b6285d44e545348eb401'],
  ['作者@bilibili-插件', 'c1f29dc947dbb27a0a8e182e31a924240666b8aa253f9bf09dbcc76a1ce51041'],
  ['a'.repeat(55), '9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318'],
  ['a'.repeat(56), 'b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a'],
  ['a'.repeat(63), '7d3e74a05d7db15bce4ad9ec0658ea98e3f06eeecf16b4c6fff2da457ddc2f34'],
  ['a'.repeat(64), 'ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb'],
  ['a'.repeat(65), '635361c48bb9eab14198e76ea8ab7f1a41685d6ad62aa9146d301d4f17eb0ae0'],
  ['a'.repeat(1000), '41edece42d63e8d9bf515a9ba6932e1c20cbc9f5a5d134645adb5db1b9737ea3'],
]

describe('sha256Hex', () => {
  test('与 shasum 向量一致', () => {
    for (const [input, expected] of VECTORS) expect(sha256Hex(input)).toBe(expected)
  })

  test('与 Web Crypto 在随机输入上逐字节一致', async () => {
    for (let length = 0; length < 200; length += 7) {
      const text = Array.from({ length }, (_, index) => String.fromCodePoint(0x20 + ((index * 131 + length * 17) % 0x2000))).join('')
      const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(text))
      const expected = Array.from(new Uint8Array(digest), (byte) => byte.toString(16).padStart(2, '0')).join('')
      expect(sha256Hex(text)).toBe(expected)
    }
  })
})
