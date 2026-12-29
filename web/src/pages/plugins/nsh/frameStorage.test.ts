import { describe, expect, test } from 'bun:test'
import { createFrameStorage } from './frameStorage'

function open(initial: [string, string][] = []) {
  const writes: [string, string | null][] = []
  return { writes, storage: createFrameStorage(initial, (key, value) => writes.push([key, value])) }
}

describe('createFrameStorage', () => {
  test('reads what was stored and forwards only real changes', () => {
    const { storage, writes } = open([['a', '1'], ['b', '2']])
    expect([storage.length, storage.key(0), storage.getItem('b'), storage.getItem('missing'), storage.key(9)]).toEqual([2, 'a', '2', null, null])
    storage.setItem('a', '1')
    storage.setItem('a', '3')
    storage.removeItem('missing')
    storage.removeItem('b')
    expect(writes).toEqual([['a', '3'], ['b', null]])
    expect(storage.length).toBe(1)
  })

  test('clear removes every key from the store', () => {
    const { storage, writes } = open([['a', '1'], ['b', '2']])
    storage.clear()
    expect(storage.length).toBe(0)
    expect(writes).toEqual([['a', null], ['b', null]])
  })

  test('a write over a limit throws, keeps the old value and is not forwarded', () => {
    const { storage, writes } = open([['a', 'old']])
    // 按 UTF-8 字节计：每个汉字 3 字节。
    expect(() => storage.setItem('a', '字'.repeat(400_000))).toThrow('byte limit')
    expect(storage.getItem('a')).toBe('old')
    for (let i = 1; i < 4096; i += 1) storage.setItem(`k${i}`, '')
    expect(() => storage.setItem('one-more', '')).toThrow('key limit')
    storage.removeItem('k1')
    storage.setItem('one-more', '')
    expect(writes.at(-1)).toEqual(['one-more', ''])
  })

  test('the total limit counts replaced and removed values once', () => {
    const { storage } = open()
    const value = 'x'.repeat(1_000_000)
    for (let i = 0; i < 8; i += 1) storage.setItem(`v${i}`, value)
    expect(() => storage.setItem('v8', value)).toThrow('byte limit')
    storage.setItem('v0', 'small')
    storage.setItem('v8', value)
    expect(storage.getItem('v8')?.length).toBe(1_000_000)
  })
})
