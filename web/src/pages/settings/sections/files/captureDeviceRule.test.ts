import { expect, test } from 'bun:test'
import { editCaptureDeviceRules, parseCaptureDeviceRules } from './captureDeviceRule'

test('a live preference update cannot move or replace the rule under an open editor', () => {
  const original = parseCaptureDeviceRules('jpg=cloud:a\nmp4=link:b')[1]!
  expect(editCaptureDeviceRules('mp4=link:b\nzip=cloud:c', original, 'png=cloud:d')).toBeNull()
  expect(editCaptureDeviceRules('jpg=cloud:a\nmp4=link:new', original, null)).toBeNull()
  expect(editCaptureDeviceRules('jpg=cloud:a', original, 'png=cloud:d')).toBeNull()
})

test('an edit is applied to the live preference when the original row is unchanged', () => {
  const original = parseCaptureDeviceRules('# preserve this line\n.jpg = cloud:a\nmp4=link:b')[0]!
  const latest = '# preserve this line\n.jpg = cloud:a\nzip=link:c'
  expect(editCaptureDeviceRules(latest, original, 'png=cloud:d')).toBe('# preserve this line\npng=cloud:d\nzip=link:c')
  expect(editCaptureDeviceRules(latest, null, 'png=cloud:d')).toBe(`${latest}\npng=cloud:d`)
})
