import { describe, expect, test } from 'bun:test'
import { buildLocalView, sourcePageUrl, urlHost } from './task'
import { normalizeTask } from '../../../lib/rpc/normalize'

describe('sourcePageUrl（与 GPUI source_page_url 同组用例）', () => {
  test('只放行有 host 的 http(s) 来源页', () => {
    for (const web of ['https://a.example/p?q=1', 'HTTP://a.example', 'http://[::1]:8080/']) {
      expect(sourcePageUrl({ referrer: web })).toBe(web)
    }
  })

  test('其他协议、空 host 与前导空白只显示不打开', () => {
    for (const blocked of [
      '',
      'https://',
      'file:///etc/passwd',
      'javascript:alert(1)//https://x',
      'ftp://a.example/',
      'chrome-extension://abc/page.html',
      ' https://a.example/',
    ]) {
      expect(sourcePageUrl({ referrer: blocked })).toBeNull()
    }
  })
})

test('urlHost：只有指向站点的链接才有主机（与 GPUI url_host 同组用例）', () => {
  expect(urlHost('https://u:p@host.example:443/x')).toBe('host.example')
  expect(urlHost('http://[::1]:80/')).toBe('::1')
  expect(urlHost('FTP://files.example/a')).toBe('files.example')
  for (const link of ['magnet:?xt=abc', 'torrent-file://a.torrent', 'ed2k://|file|a.bin|1|ff|/', 'thunder://QUFodHRwWlo=', '']) {
    expect(urlHost(link)).toBe('')
  }
})

test('task glyph kind uses real directory evidence, not BT protocol or a missing suffix', () => {
  const base = { taskId: 't', url: 'https://example.test/Film.torrent', fileName: 'README', saveDir: '/downloads', status: 3, downloadedBytes: 0, totalBytes: 0, createdAt: '1' }
  const view = (patch: Parameters<typeof normalizeTask>[0]) => buildLocalView(normalizeTask(patch), null, false, null, undefined, true)
  expect(view(base).kind).toBe('other')
  expect(view({ ...base, url: 'magnet:?xt=x' }).kind).toBe('other')
  expect(view({ ...base, fileName: 'Film.mkv', isDirectory: true }).kind).toBe('directory')
  expect(view({ ...base, fileName: 'Film.mkv', isDirectory: false }).kind).toBe('video')
})
