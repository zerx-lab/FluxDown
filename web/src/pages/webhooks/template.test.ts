import { describe, expect, test } from 'bun:test'
import { formEncode, generateSecret, previewRequest, renderPreview, resolveServerChanUrl, urlErrorKey, urlHintKey } from './template'

describe('webhook template preview', () => {
  test('placeholders are substituted, unknown segments and stray braces are kept', () => {
    expect(renderPreview('{"text":"{task.fileName} · {task.totalBytesHuman}"}', false)).toBe(
      '{"text":"ubuntu-24.04.2-desktop-amd64.iso · 6.0 GB"}',
    )
    expect(renderPreview('{unknown} {{ {', false)).toBe('{unknown} {{ {')
    expect(renderPreview('q={event.summary}', true)).toBe('q=ubuntu-24.04.2-desktop-amd64.iso+%C2%B7+6.0+GB')
    expect(renderPreview('"{event.title}"', false)).toBe('"Download completed"')
  })

  test('form encoding preserves component-safe characters and encodes separators', () => {
    expect(formEncode("a b-_.!~*'()")).toBe("a+b-_.!~*'()")
    expect(formEncode('/?&=')).toBe('%2F%3F%26%3D')
  })
})

describe('webhook url validation', () => {
  test('empty passes, https passes, http requires the opt-in', () => {
    expect(urlErrorKey('', false)).toBeNull()
    expect(urlErrorKey('https://ntfy.sh/topic', false)).toBeNull()
    expect(urlErrorKey('http://192.168.1.2:8123/api', false)).toBe('webhookUrlWarnHttp')
    expect(urlErrorKey('http://192.168.1.2:8123/api', true)).toBeNull()
  })

  test('other schemes and empty hosts are invalid', () => {
    expect(urlErrorKey('ftp://host', true)).toBe('webhookUrlInvalid')
    expect(urlErrorKey('https:///path', true)).toBe('webhookUrlInvalid')
    expect(urlErrorKey('not a url', true)).toBe('webhookUrlInvalid')
  })
})

describe('webhook secret', () => {
  test('whsec_ + 32 hex, different every time', () => {
    const secret = generateSecret()
    expect(secret.length).toBe(38)
    expect(secret.startsWith('whsec_')).toBeTruthy()
    expect(/^[0-9a-f]{32}$/.test(secret.slice(6))).toBeTruthy()
    expect(generateSecret()).not.toBe(secret)
  })
})

describe('webhook url hint', () => {
  test('ntfy and dingtalk get their own hints, everything else the generic one', () => {
    expect(urlHintKey('ntfy')).toBe('webhookUrlHintNtfy')
    expect(urlHintKey('dingtalk')).toBe('webhookUrlHintDingtalk')
    expect(urlHintKey('wecom')).toBe('webhookUrlHint')
    expect(urlHintKey('custom')).toBe('webhookUrlHint')
  })
})

describe('serverchan url routing and validation', () => {
  test('resolves Max, SC3, and Turbo SendKeys with case preserved', () => {
    expect(resolveServerChanUrl('scx-12345-AbCdEfGhIjKlMnOpQrStUvWx')).toBe(
      'https://12345.max.ft07.com/scx-12345-AbCdEfGhIjKlMnOpQrStUvWx.send',
    )
    expect(resolveServerChanUrl('  scx-12345-AbCdEfGhIjKlMnOpQrStUvWx  ')).toBe(
      'https://12345.max.ft07.com/scx-12345-AbCdEfGhIjKlMnOpQrStUvWx.send',
    )
    expect(resolveServerChanUrl('sctp12345tAbCdEf')).toBe(
      'https://12345.push.ft07.com/send/sctp12345tAbCdEf.send',
    )
    expect(resolveServerChanUrl('SCT12345TAbCdEf')).toBe(
      'https://sctapi.ftqq.com/SCT12345TAbCdEf.send',
    )
    // Case-sensitive prefix: SCX- does not match Max.
    expect(resolveServerChanUrl('SCX-12345-AbCdEf')).toBe(
      'https://sctapi.ftqq.com/SCX-12345-AbCdEf.send',
    )
    // Reroutes scx- / sctp pasted into old Turbo URL.
    expect(resolveServerChanUrl('https://sctapi.ftqq.com/scx-12345-AbCdEfGhIjKlMnOpQrStUvWx.send')).toBe(
      'https://12345.max.ft07.com/scx-12345-AbCdEfGhIjKlMnOpQrStUvWx.send',
    )
    expect(resolveServerChanUrl('https://sctapi.ftqq.com/sctp12345tAbCdEf.send')).toBe(
      'https://12345.push.ft07.com/send/sctp12345tAbCdEf.send',
    )
  })

  test('rejects invalid scx- and sctp keys without falling back to Turbo', () => {
    for (const bad of [
      'scx-0-abc',
      'scx-01-abc',
      'scx-abc-def',
      'scx-1-',
      'scx-1',
      'scx-123456789012345678901-abc',
      'sctpabc',
      'sctp12345',
      'sctptAbCdEf',
      'https://sctapi.ftqq.com/scx-0-abc.send',
      'https://12345.max.ft07.com/scx-1-.send',
    ]) {
      expect(resolveServerChanUrl(bad)).toBeNull()
      expect(urlErrorKey(bad, false, 'serverchan')).toBe('webhookUrlInvalid')
    }
  })

  test('accepts raw SendKeys only for serverchan preset and previews resolved URL', () => {
    expect(urlErrorKey('scx-12345-AbCdEfGhIjKlMnOpQrStUvWx', false, 'serverchan')).toBeNull()
    expect(urlErrorKey('sctp12345tAbCdEf', false, 'serverchan')).toBeNull()
    expect(urlErrorKey('SCT12345TAbCdEf', false, 'serverchan')).toBeNull()
    expect(urlErrorKey('https://12345.max.ft07.com/scx-12345-AbCdEfGhIjKlMnOpQrStUvWx.send', false, 'serverchan')).toBeNull()
    expect(urlErrorKey('not a url', false, 'serverchan')).toBe('webhookUrlInvalid')
    expect(urlErrorKey('scx-12345-AbCdEfGhIjKlMnOpQrStUvWx', false, 'custom')).toBe('webhookUrlInvalid')

    const preview = previewRequest({
      url: 'scx-12345-AbCdEfGhIjKlMnOpQrStUvWx',
      firstEvent: 'task.completed',
      signEnabled: false,
      template: '',
      preset: {
        id: 'serverchan',
        label: 'Server酱',
        urlPlaceholder: 'https://<uid>.max.ft07.com/<SendKey>.send',
        defaultTemplate: '{"title":"{event.title}","desp":"{event.summary}"}',
        contentType: 'application/json',
      },
    })
    expect(preview.startsWith('POST https://12345.max.ft07.com/scx-12345-AbCdEfGhIjKlMnOpQrStUvWx.send\n')).toBe(true)
  })
})
