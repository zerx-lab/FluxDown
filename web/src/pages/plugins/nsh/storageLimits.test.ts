import { expect, test } from 'bun:test'
import { BoundedEntries } from './storageLimits'

test('content already over the limit still loads and can shrink but not grow', () => {
  const megabyte = 'x'.repeat(1024 * 1024 - 8)
  const entries = new BoundedEntries(Array.from({ length: 9 }, (_, index) => [`k${index}`, megabyte] as const))
  expect(entries.map.size).toBe(9)
  expect(() => entries.set('more', megabyte)).toThrow('byte limit')
  entries.set('k0', 'small')
  expect(entries.map.get('k0')).toBe('small')
  entries.delete('k1')
  entries.set('more', 'fits')
  expect(entries.map.get('more')).toBe('fits')
})
