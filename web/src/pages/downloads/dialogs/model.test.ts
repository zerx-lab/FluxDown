import { describe, expect, test } from 'bun:test'
import {
  activeRename, appendLiteralEntries, batchExportRow, buildBatch, buildRequests, captureEntry,
  captureNameSuggestions, captureResolveParams, capturedReferrer, checkDraftPreflight, downloadFileName, recordingFileName,
  draftLookups, draftPreflight, editUrlDraft, parseEntries, parseFlvInput, parseManualInput, parseUrlDraft, preflightFileName, removeDraftUrls,
} from './model'
import type { DraftOptions } from './model'
import type { DaemonPreflightCreateResult } from '../../../lib/rpc'
import { LOCAL_TARGET } from './target'

describe('explicit HTTP-FLV input', () => {
  test('preview and category use the recording output rather than the signed URL path', () => {
    expect(recordingFileName(null)).toEqual({ value: 'live.flv', override: '', output: 'live.flv' })
    expect(recordingFileName('')).toEqual({ value: '', override: '', output: 'live.flv' })
    expect(recordingFileName('  现场  直播.mpd ').output).toBe('现场  直播.mpd.flv')
    expect(recordingFileName('جلسة.FLV').output).toBe('جلسة.FLV')
  })

  test('preserves one literal signed stream URL without expanding it or extracting command options', () => {
    for (const url of [
      'https://例子.测试/直播/[01-03]?token=a%2Fb+z',
      'HTTP://[::1]:8080/live',
      `https://example.test/مباشر?signature=${'a'.repeat(8192)}`,
    ]) {
      expect(parseFlvInput(`  ${url}\r\n`).entries).toEqual([{ url, fileName: '', checksum: '' }])
    }
    expect(parseManualInput('https://example.test/[01-03].flv').entries.map((item) => item.url)).toEqual([
      'https://example.test/01.flv', 'https://example.test/02.flv', 'https://example.test/03.flv',
    ])
  })

  test('only explicit mode withholds a pasted link from every pre-submission lookup', () => {
    const url = 'https://example.test/live.flv#recordFlv=true'
    const ordinary = parseManualInput(url).entries
    expect(draftLookups(ordinary, false, true, '')).toEqual({ probeUrl: url, siteUrl: url, preflightUrl: url })
    const live = parseFlvInput(url).entries
    expect(draftLookups(live, true, true, '')).toEqual({ probeUrl: '', siteUrl: '', preflightUrl: '' })
    expect(draftLookups(ordinary, false, true, 'renamed.flv')).toEqual({ probeUrl: '', siteUrl: url, preflightUrl: url })
  })

  test('does not silently pick one URL or turn unsupported input into a task', () => {
    const url = 'https://example.test/a'
    for (const input of [
      '', 'https://', 'http:///stream', 'https://[bad', 'http://example.test:99999/live',
      'rtmp://example.test/live', 'ftp://example.test/live.flv', 'magnet:?xt=urn:btih:abc',
      `${url}\n${url}`, `${url} ${url}`, `${url}\n out=live.flv`, `${url}\n checksum=md5=abc`,
      `aria2c --header="Authorization: secret" ${url}`, `curl -X POST ${url}`,
    ]) {
      expect(parseFlvInput(input).entries).toEqual([])
    }
  })
})

describe('parseEntries', () => {
  const entry = (url: string, fileName = '') => ({ url, fileName, checksum: '' })

  test('单独一行的 40 位十六进制 BT 哈希补全为磁力链接（#169）', () => {
    const hash = '0f17f24d7b265ff655a356f2787d3ed52ef8d3a2'
    const magnet = `magnet:?xt=urn:btih:${hash}`
    expect(parseManualInput(hash).entries).toEqual([entry(magnet)])
  })

  test('缩进的 BT 哈希另起一条下载，前后选项各归其主', () => {
    const hash = '0f17f24d7b265ff655a356f2787d3ed52ef8d3a2'
    const url = `https://a.example/${hash}`
    const mixed = 'B0ee2F31fc19C9cf45aF80871606214a5f9Dc4a6'
    const upper = hash.toUpperCase()
    const text = `${url}\n  checksum=sha-1=${hash}\n\t${mixed}  \n  out=a.bin\n${upper}`
    for (const loose of [false, true]) {
      expect(parseEntries(text, loose)).toEqual([
        { ...entry(url), checksum: `sha-1=${hash}` },
        entry(`magnet:?xt=urn:btih:${mixed}`, 'a.bin'),
        entry(`magnet:?xt=urn:btih:${upper}`),
      ])
    }
  })

  test('不把长度不符、含非十六进制字符或夹在文本中的哈希当作磁链', () => {
    const short = 'a'.repeat(39)
    expect(parseEntries(`${short}\n${short}00\n${short}g\nhash: ${short}0\n${short}0.txt`, true)).toEqual([])
  })

  test('手动输入：查询串里未编码的空格属于链接（#131）', () => {
    expect(parseEntries(
      'http://a.example/x.zip?n=aaa bbb ccc  \nhttps://b.example/y?q=1 2 https://c.example/z.bin', false,
    )).toEqual([entry('http://a.example/x.zip?n=aaa bbb ccc'), entry('https://b.example/y?q=1 2')])
  })

  test('迅雷链接与 http(s) / ftp 同等识别，原样保留（#696）', () => {
    expect(parseEntries(
      'thunder://QUFodHRwOi8vYS5iL2MuemlwWlo=\n  out=c.zip\nTHUNDER://QUFodHRwOi8vYS5iL2QuemlwWlo= 迅雷\nhttps://a.example/x?q=1 2 thunder://QUFodHRwOi8vYS5iL2MuemlwWlo=',
      false,
    )).toEqual([
      entry('thunder://QUFodHRwOi8vYS5iL2MuemlwWlo=', 'c.zip'),
      entry('THUNDER://QUFodHRwOi8vYS5iL2QuemlwWlo='),
      entry('https://a.example/x?q=1 2'),
    ])
    expect(parseEntries('迅雷：thunder://QUFodHRwOi8vYS5iL2MuemlwWlo=.\n', true))
      .toEqual([entry('thunder://QUFodHRwOi8vYS5iL2MuemlwWlo=')])
  })

  test('移除捕获链接时保留下一行缩进的 BT 哈希', () => {
    const url = 'https://a.example/x'
    const hash = '  0f17f24d7b265ff655a356f2787d3ed52ef8d3a2'
    const draft = { text: [url, hash].join('\n'), literalUrls: new Set<string>() }
    expect(removeDraftUrls(draft, new Set([url])).text).toBe(hash)
  })

  test('删除一行时，带空格的查询串与迅雷链接都能对上', () => {
    const rows = ['https://a.example/x?q=1 2', 'thunder://QUFodHRwOi8vYS5iL2MuemlwWlo=', 'https://b.example/y']
    const draft = { text: rows.join('\n'), literalUrls: new Set<string>() }
    expect(removeDraftUrls(draft, new Set(rows.slice(0, 2))).text).toBe('https://b.example/y')
  })
})

describe('captureEntry', () => {
  test('省略与 URL 末段（含百分号解码后）相同的 out=', () => {
    expect(captureEntry('https://x.example/a.zip?s=1', 'a.zip').fileName).toBe('')
    expect(captureEntry('https://x.example/%E4%B8%AD.zip', '中.zip').fileName).toBe('')
    expect(captureEntry('https://x.example/a%20b.zip', 'a b.zip').fileName).toBe('')
  })

  test('真正改名或解码失败时保留 out=', () => {
    expect(captureEntry('https://x.example/%E4%B8%AD.zip', 'other.zip').fileName).toBe('other.zip')
    expect(captureEntry('https://x.example/%B6%D4.zip', '对.zip').fileName).toBe('对.zip')
    expect(captureEntry('https://x.example/%B6%D4.zip', '%B6%D4.zip').fileName).toBe('')
    expect(captureEntry('https://x.example/', 'index.html').fileName).toBe('index.html')
  })
})

describe('captureNameSuggestions', () => {
  const url = 'https://a.example/fetch%2Epdf?download=abc.zip'
  const capture = { url, transactionId: 'tx', fileName: 'scan.pdf', nameHints: { linkText: '公告/修订:\u0085  第 2.1 期 ', pageTitle: 'Notice.docx' } }

  test('keeps the captured type and cleans control characters and unsafe path separators', () => {
    expect(captureNameSuggestions({ ...capture, fileName: 'C:\\Downloads\\scan.PDF', plainGet: true }, 'result.zip')).toEqual([
      { label: 'downloadNameFromLinkText', fileName: '公告_修订_  第 2.1 期.PDF', extension: '.PDF' },
      { label: 'downloadNameFromPageTitle', fileName: 'Notice.docx.PDF', extension: '.PDF' },
    ])
    const archive = { ...capture, fileName: '/home/a.tar.gz', nameHints: { linkText: 'مرحبا  e\u0301.Tar.Gz', pageTitle: 'مرحبا  e\u0301.Tar.Gz' } }
    expect(captureNameSuggestions(archive)).toEqual([{ label: 'downloadNameFromLinkText', fileName: 'مرحبا  e\u0301.Tar.Gz', extension: '.Tar.Gz' }])
  })

  test('does not infer a type from an unrelated anonymous response, script, version or query', () => {
    const item = { url, fileName: '.hidden', nameHints: { linkText: ' . \t ... ', pageTitle: 'Notice' } }
    expect(captureNameSuggestions(undefined)).toEqual([])
    expect(captureNameSuggestions({ url, fileName: 'file.zip' })).toEqual([])
    expect(captureNameSuggestions(item, 'public.zip')).toEqual([{ label: 'downloadNameFromPageTitle', fileName: 'Notice', extension: '' }])
    const plain = { ...item, plainGet: true }
    expect(captureNameSuggestions(plain)[0].fileName).toBe('Notice')
    expect(captureNameSuggestions(plain, 'public.zip')[0].fileName).toBe('Notice.zip')
    expect(captureNameSuggestions(plain, 'index.PHP')[0].fileName).toBe('Notice.pdf')
    expect(captureNameSuggestions({ ...plain, fileName: 'v2.1', url: 'https://a/fetch.aspx?name=abc.zip' }, '')[0].fileName).toBe('Notice')
  })

  test('choosing a suggestion applies only to the current single capture', () => {
    const entry = captureEntry(url, capture.fileName)
    const [suggestion] = captureNameSuggestions(capture)
    const choice = { fileName: suggestion.fileName, transactionId: capture.transactionId }
    expect(downloadFileName([entry], activeRename(choice, capture), capture.fileName, null).override).toBe('公告_修订_  第 2.1 期.pdf')
    expect(downloadFileName([entry, captureEntry('https://b/', '')], choice.fileName, '', null).override).toBe('')
    expect(activeRename(choice, { transactionId: 'replacement' })).toBeNull()
    expect(activeRename(choice, undefined)).toBeNull()
  })

  test('strips bidi formatting from untrusted suggestions before applying the known extension', () => {
    const controls = '\u061C\u200E\u200F\u202A\u202B\u202C\u202D\u202E\u2066\u2067\u2068\u2069'
    const nameHints = { linkText: `تقرير ${controls}gpj.exe`, pageTitle: ` .${controls}. ` }
    expect(captureNameSuggestions({ ...capture, nameHints })).toEqual([
      { label: 'downloadNameFromLinkText', fileName: 'تقرير gpj.exe.pdf', extension: '.pdf' },
    ])
    expect(captureNameSuggestions({ ...capture, fileName: '', nameHints })).toEqual([
      { label: 'downloadNameFromLinkText', fileName: 'تقرير gpj.exe', extension: '.exe' },
    ])
  })
})

describe('draft preflight', () => {
  const draft = {
    visible: true,
    target: LOCAL_TARGET,
    url: 'https://example.test/fetch',
    fileName: 'Notice.pdf',
    saveDir: '/downloads',
    offeredDir: '/downloads',
    route: null,
  }

  test('uses the routed destination but respects explicit directories', () => {
    const route = { rules: [{ matchMode: 'extension', extensions: ['pdf'], saveDir: '\\\\nas\\team\\  公告' }] }
    expect(draftPreflight({ ...draft, route, fileName: 'project/公告.pdf' })).toEqual({
      url: draft.url, saveDir: '/downloads', fileName: 'project/公告.pdf', categoryRoute: route,
    })
    expect(draftPreflight({ ...draft, route, fileName: '公告', nameHint: 'scan.pdf' })).toEqual({
      url: draft.url, saveDir: '/downloads', fileName: '公告', nameHint: 'scan.pdf', categoryRoute: route,
    })
    expect(draftPreflight({ ...draft, route, fileName: 'Notice.txt', saveDir: '\\\\nas\\team\\  公告' })?.saveDir).toBe('/downloads')
    expect(draftPreflight({ ...draft, saveDir: ' /chosen path ' })?.saveDir).toBe('/chosen path')
    expect(draftPreflight({ ...draft, saveDir: '  ', nameHint: 'scan.pdf' })).toEqual({ url: draft.url, fileName: '', saveDir: '' })
  })

  test('checks a capture only for duplicate URLs when the agent can still route it', () => {
    const route = { rules: [{ matchMode: 'extension', extensions: ['pdf'], saveDir: '/papers' }] }
    const captureDraft = { ...draft, captured: true, saveDir: '/papers', nameHint: 'scan.pdf' }
    expect(draftPreflight({ ...captureDraft, route })).toEqual({ url: draft.url, fileName: '', saveDir: '' })
    expect(draftPreflight({ ...captureDraft, route: null })).toEqual({
      url: draft.url, fileName: draft.fileName, saveDir: '/papers', nameHint: 'scan.pdf',
    })
  })

  test('does not probe while hidden, in a batch, or targeting a dispatch-only device', () => {
    expect(draftPreflight({ ...draft, visible: false })).toBeNull()
    expect(draftPreflight({ ...draft, url: '' })).toBeNull()
    expect(draftPreflight({ ...draft, url: 'magnet:?xt=urn:btih:123' })).toBeNull()
    expect(draftPreflight({ ...draft, target: 'cloud:device' })).toBeNull()
    expect(draftPreflight({ ...draft, target: 'link:device' })).toBeNull()
  })

  test('ignores an old in-flight reply after an edit and stays silent on old hosts', async () => {
    const params = { url: draft.url, fileName: 'Old name.pdf', saveDir: '/old' }
    let resolveOld!: (result: DaemonPreflightCreateResult) => void
    const old = new Promise<DaemonPreflightCreateResult>((resolve) => {
      resolveOld = resolve
    })
    const cancel = new AbortController()
    const shown: DaemonPreflightCreateResult[] = []
    const show = (result: DaemonPreflightCreateResult) => shown.push(result)
    const pending = checkDraftPreflight(params, () => old, cancel.signal, show)
    cancel.abort()
    const current = { url: draft.url, fileName: draft.fileName, saveDir: '/projects' }
    const { signal } = new AbortController()
    await checkDraftPreflight(current, async () => ({ activeDuplicate: true }), signal, show)
    resolveOld({ activeDuplicate: false, fileConflict: true })
    await pending
    await checkDraftPreflight(current, async () => { throw new Error('Method not found') }, signal, show)
    expect(shown).toEqual([{ activeDuplicate: true }])
  })
})

describe('capturedReferrer', () => {
  const one = [{ url: 'https://a.example/x', fileName: '', checksum: '' }]
  const two = [...one, { url: 'https://b.example/y', fileName: '', checksum: '' }]
  const page = { url: 'https://a.example/x', referrer: ' https://site.example/v/1 ' }

  test('仅单条捕获带入 http(s) 来源页', () => {
    expect(capturedReferrer(one, [page])).toBe('https://site.example/v/1')
    expect(capturedReferrer(two, [page])).toBe('')
    expect(capturedReferrer([{ url: 'https://other.example/z', fileName: '', checksum: '' }], [page])).toBe('')
  })

  test('占位 / 非 http(s) / `://` 后为空不带入，scheme 不分大小写', () => {
    for (const junk of ['', 'about:client', 'file:///etc/passwd', 'javascript://x', 'https://']) {
      expect(capturedReferrer(one, [{ url: 'https://a.example/x', referrer: junk }])).toBe('')
    }
    expect(capturedReferrer(one, [{ url: 'https://a.example/x', referrer: 'HTTP://Site.example/' }])).toBe('HTTP://Site.example/')
  })
})

describe('buildRequests', () => {
  const options: DraftOptions = {
    saveDir: '/dl',
    segments: 0,
    cookies: '',
    referrer: 'https://site.example/video/1',
    proxyUrl: '',
    userAgent: '',
    queueId: 'main',
    checksum: '',
    ignoreTlsErrors: false,
    headers: {},
    startPaused: false,
    rename: '',
    httpUser: '',
    httpPassword: '',
    saveSiteAuth: false,
  }

  const url = 'https://example.test/content'
  const fileName = 'suggestion.zip'
  const capture = { transactionId: 'original', url, fileName }
  const original = appendLiteralEntries({ text: '', literalUrls: new Set() }, [captureEntry(url, fileName, capture.transactionId)])

  test('capture.resolve uses the current transaction unless the user explicitly chose a name', () => {
    const replacement = { ...capture, transactionId: 'replacement', fileName: 'new.pdf' }
    const explicitOut = editUrlDraft(original, original.text, original.text.length, fileName)
    const typedFirst = appendLiteralEntries({ text: original.text, literalUrls: new Set() }, [captureEntry(url, fileName, 'original')])
    const command = `aria2c -o ${fileName} ${url}`
    const explicitCommand = editUrlDraft(original, command, command.length, command)
    for (const [draft, pending, rename, explicit] of [
      [original, capture, '', false],
      [original, replacement, '', false],
      [explicitOut, capture, '', true],
      [typedFirst, capture, '', true],
      [original, capture, fileName, true],
      [explicitOut, replacement, '', true],
      [explicitCommand, capture, '', true],
      [explicitCommand, replacement, '', true],
    ] as const) {
      const { entries } = parseUrlDraft(draft, [pending])
      const [request] = buildRequests(entries, { ...options, rename })
      const params = captureResolveParams(pending.transactionId, entries[0], request, rename, true)
      expect(params).toMatchObject({
        transactionId: pending.transactionId, accepted: true, disableCategoryRoute: true,
        fileNameExplicit: explicit, request: { url, fileName: explicit ? fileName : '' },
      })
    }
  })

  test('preflight uses the same capture name and extension reference as submission', () => {
    const previous = { transactionId: capture.transactionId, fileName: 'old choice.zip' }
    const pending = { ...capture, transactionId: 'replacement', fileName: 'current.pdf' }
    const [entry] = parseUrlDraft(original, [pending]).entries
    const rename = activeRename(previous, pending) ?? ''
    expect(preflightFileName(entry, rename, pending.fileName, 'anonymous.zip')).toEqual({ fileName: 'current.pdf' })
    expect(preflightFileName(entry, rename, '', 'anonymous.zip')).toEqual({ fileName: '' })

    const text = `${url}\n  out=project/公告`
    const out = editUrlDraft(original, text, text.length, 'project/公告')
    const [explicit] = parseUrlDraft(out, [pending]).entries
    const [request] = buildRequests([explicit], { ...options, saveDir: '/chosen' })
    const params = captureResolveParams(pending.transactionId, explicit, request, '', true)
    expect(draftPreflight({
      visible: true, target: LOCAL_TARGET, url, saveDir: request.saveDir ?? '', offeredDir: '/dl',
      captured: true, route: null, ...preflightFileName(explicit, '', pending.fileName, 'anonymous.zip'),
    })).toEqual({ url, saveDir: '/chosen', fileName: params.request?.fileName, nameHint: 'current.pdf' })
    expect(preflightFileName(explicit, 'Notice', pending.fileName, 'anonymous.zip')).toEqual({
      fileName: 'Notice', nameHint: 'current.pdf',
    })
  })

  test('retiring an earlier capture keeps the next name bound to its transaction', () => {
    const first = 'https://example.test/done'
    const draft = appendLiteralEntries({ text: '', literalUrls: new Set() }, [
      captureEntry(first, 'done.zip', 'done'),
      captureEntry(url, fileName, 'original'),
    ])
    const retained = removeDraftUrls(draft, new Set([first]))
    expect(parseUrlDraft(retained, [capture]).entries).toMatchObject([
      { url, fileName, hintTransactionId: capture.transactionId },
    ])
  })

  test('unrelated edits, command continuations and retries preserve only untouched browser hints', () => {
    const prefix = 'aria2c -x 2 \\\n  https://example.test/other\n'
    const withCommand = editUrlDraft(original, prefix + original.text, prefix.length, prefix)
    const suffix = '\nhttps://example.test/second\n  out=suggestion.zip'
    const text = withCommand.text + suffix
    const edited = editUrlDraft(withCommand, text, text.length, suffix)
    const retained = parseUrlDraft(edited, [capture]).entries.slice(1)
    const retry = appendLiteralEntries({ text: '', literalUrls: new Set() }, retained)
    const { items } = buildBatch(parseUrlDraft(retry, []).entries, options)
    expect(items).toEqual([
      { url, fileName, checksum: '', nameIsHint: true },
      { url: 'https://example.test/second', fileName, checksum: '' },
    ])
  })

  test('来源页进入每条请求，留空保持空串', () => {
    const entries = [
      { url: 'https://a/1', fileName: '', checksum: '' },
      { url: 'https://a/2', fileName: '', checksum: '' },
    ]
    expect(buildRequests(entries, options).map((request) => request.referrer)).toEqual(['https://site.example/video/1', 'https://site.example/video/1'])
    expect(buildRequests(entries, { ...options, referrer: '' })[0].referrer).toBe('')
  })
})

describe('downloadFileName', () => {
  const url = 'https://example.com/old%20name.zip?token=1'
  const { entries } = parseManualInput(url)
  const probe = { url, fileName: '下载  📦.tar.gz' }

  test('shows a decoded URL name until the current link has a response name', () => {
    expect(downloadFileName(entries, null, '', { ...probe, url: 'https://old.example/' })).toEqual({
      value: 'old name.zip', override: '',
    })
    expect(downloadFileName(entries, null, '', probe)).toEqual({ value: '下载  📦.tar.gz', override: '' })
  })

  test('keeps a custom name through late probe results and restores the suggestion after a clear', () => {
    const draft = '  مرحبا.7z.001  '
    expect(downloadFileName(entries, draft, '', probe)).toEqual({ value: draft, override: draft.trim() })
    expect(downloadFileName(entries, '', '', probe)).toEqual({ value: '', override: '' })
    expect(downloadFileName(entries, null, '', probe)).toEqual({ value: probe.fileName, override: '' })
  })

  test('suggests a capture name without overriding an explicit out= name', () => {
    const name = '无扩展名'
    expect(downloadFileName(entries, null, name, probe)).toEqual({ value: name, override: '' })
    const output = parseManualInput(`${url}\n  out=explicit.zip`).entries
    expect(downloadFileName(output, null, name, probe)).toEqual({ value: 'explicit.zip', override: '' })
  })
})

describe('manual HTTP filename ranges', () => {
  const urls = (text: string) => parseManualInput(text).entries.map((item) => item.url)

  test('expands an inclusive series and previews the endpoints without rewriting URL data', () => {
    const prefix = 'HTTPS://[2001:db8::1]/目录/组合e\u0301😀'
    const suffix = '.tar.gz?token=a%2Fb&next=[003-004]#part[005-006]'
    const parsed = parseManualInput(`${prefix}[001-215]${suffix}`)
    expect(parsed.entries).toHaveLength(215)
    expect(parsed.rangeCount).toBe(215)
    expect(parsed.rangeLimitExceeded).toBe(false)
    const first = `${prefix}001${suffix}`
    const last = `${prefix}215${suffix}`
    expect(parsed.entries[0].url).toBe(first)
    expect(parsed.entries[214].url).toBe(last)
    expect(parsed.rangePreview).toEqual({ first, last })
  })

  test('uses the start width, supports zero and does not truncate growing numbers', () => {
    expect(urls('https://a/[9-011].zip')).toEqual(['https://a/9.zip', 'https://a/10.zip', 'https://a/11.zip'])
    expect(urls('https://a/[000-2].zip')).toEqual(['https://a/000.zip', 'https://a/001.zip', 'https://a/002.zip'])
    expect(urls('https://a/[9007199254740992-9007199254740993].zip')).toEqual([
      'https://a/9007199254740992.zip', 'https://a/9007199254740993.zip',
    ])
    const padding = '0'.repeat(80)
    expect(urls(`https://a/[${padding}1-2].zip`)).toEqual([
      `https://a/${padding}1.zip`, `https://a/${padding}2.zip`,
    ])
  })

  test('unsupported locations, protocols, descending and malformed ranges stay literal', () => {
    for (const url of [
      'https://a/[001-002]/file.zip',
      'https://a/file.zip?part=[001-002]',
      'https://a/file.zip#[001-002]',
      'https://[2001:db8::1]',
      'https://a/%5B001-002%5D.zip',
      'ftp://a/[001-002].zip',
      'magnet:?xt=urn:btih:[001-002]',
      'ed2k://|file|[001-002].zip|1|ff|/',
      'https://a/[002-001].zip',
      'https://a/[1-2][3-4].zip',
      'https://a/[[1-2]].zip',
      'https://a/[1-2]extra].zip',
      'https://a/[1-2',
      'https://a/[1-].zip',
      'https://a/[-1-2].zip',
      'https://a/[+1-2].zip',
      'https://a/[1.0-2].zip',
      'https://a/[1–2].zip',
      'https://a/[１-２].zip',
    ]) {
      const parsed = parseManualInput(url)
      expect(parsed.entries.map((item) => item.url)).toEqual([url])
      expect(parsed.rangeCount).toBe(0)
      expect(parsed.rangePreview).toBeNull()
    }
  })

  test('counts generated entries cumulatively, without consuming the limit for ordinary URLs', () => {
    const parsed = parseManualInput('https://a/plain.zip\nhttps://a/[001-500].zip\nhttps://b/[501-1000].zip\nhttps://b/plain.zip')
    expect(parsed.entries).toHaveLength(1002)
    expect(parsed.rangeCount).toBe(1000)
    expect(parsed.rangeLimitExceeded).toBe(false)
    expect(parsed.rangePreview).toEqual({ first: 'https://a/001.zip', last: 'https://b/1000.zip' })
    expect(urls(Array.from({ length: 1001 }, (_, index) => `https://a/${index}.zip`).join('\n'))).toHaveLength(1001)
  })

  test('rejects the entire form above the cumulative limit', () => {
    for (const text of [
      'https://a/plain.zip\nhttps://a/[1-1001].zip',
      'https://a/[1-500].zip\nhttps://b/plain.zip\nhttps://b/[1-501].zip',
      'https://a/[1-999999999999999999999999999999999999].zip',
    ]) {
      const parsed = parseManualInput(text)
      expect(parsed.entries).toEqual([])
      expect(parsed.rangeLimitExceeded).toBe(true)
      expect(parsed.rangePreview).toBeNull()
    }
  })

  test('keeps the first URL and its options without reducing the generated count', () => {
    const parsed = parseManualInput(
      'https://a/03.zip\n  out=first.zip\nhttps://a/[01-03].zip\nhttps://a/[01-03].zip',
    )
    expect(parsed.entries.map(({ url }) => url)).toEqual([
      'https://a/03.zip', 'https://a/01.zip', 'https://a/02.zip',
    ])
    expect(parsed.entries[0].fileName).toBe('first.zip')
    expect(parsed.rangeCount).toBe(6)
    expect(parsed.rangePreview).toEqual({ first: 'https://a/01.zip', last: 'https://a/03.zip' })
  })

  test('does not reinterpret an aria2c URL even when an identical standalone URL expands', () => {
    const url = 'https://a/[01-02].zip'
    const parsed = parseManualInput(`aria2c -U CustomAgent \\\n  -o same.zip '${url}'\n  checksum=md5=ff\n${url}`)
    expect(parsed.entries).toEqual([
      { url, fileName: 'same.zip', checksum: 'md5=ff' },
      { url: 'https://a/01.zip', fileName: '', checksum: '' },
      { url: 'https://a/02.zip', fileName: '', checksum: '' },
    ])
    expect(parsed.hints.userAgent).toBe('CustomAgent')
    expect(parsed.rangeCount).toBe(2)
  })

  test('appends literal imports without changing a duplicate manual range', () => {
    const manual = 'https://c/[05-06].zip'
    const capture = captureEntry('https://a/[01-02].zip', 'captured.zip')
    const imported = parseEntries('see https://b/[03-04].\n  out=dir/imported.zip\n  checksum=md5=aa', true)
    expect(imported).toEqual([{ url: 'https://b/[03-04]', fileName: 'dir/imported.zip', checksum: 'md5=aa' }])
    const draft = appendLiteralEntries({ text: manual, literalUrls: new Set() }, [capture, ...imported, captureEntry(manual, '')])
    const parsed = parseManualInput(draft.text, draft.literalUrls)
    expect(parsed.entries).toEqual([
      { url: 'https://c/05.zip', fileName: '', checksum: '' },
      { url: 'https://c/06.zip', fileName: '', checksum: '' },
      capture,
      ...imported,
    ])
    expect(parsed.rangeCount).toBe(2)
    expect(parseEntries(capture.url, false)).toEqual([{ url: capture.url, fileName: '', checksum: '' }])
  })

  test('retiring a captured URL keeps surviving options and does not bypass the range limit', () => {
    const retired = 'https://a/[01-02].zip'
    const remaining = 'https://b/[1-1001].zip'
    const text = `${retired}\n  out=already-sent.zip\n${remaining}\n  checksum=md5=aa`
    const next = removeDraftUrls({ text, literalUrls: new Set([retired]) }, new Set([retired]))
    expect(next.text).toBe(`${remaining}\n  checksum=md5=aa`)
    expect(parseManualInput(next.text, next.literalUrls).rangeLimitExceeded).toBe(true)

    const literal = removeDraftUrls({ text, literalUrls: new Set([retired, remaining]) }, new Set([retired]))
    expect(parseManualInput(literal.text, literal.literalUrls).entries).toEqual([
      { url: remaining, fileName: '', checksum: 'md5=aa' },
    ])

    const mixed = removeDraftUrls({
      text: `${retired}\n  out=already-sent.zip\naria2c -U CustomAgent https://b/file.zip`,
      literalUrls: new Set([retired]),
    }, new Set([retired]))
    const parsed = parseManualInput(mixed.text, mixed.literalUrls)
    expect(parsed.entries.map((entry) => entry.url)).toEqual(['https://b/file.zip'])
    expect(parsed.hints.userAgent).toBe('CustomAgent')
  })

  test('serialized command failures keep their literal meaning when retried', () => {
    const url = 'https://a/[1-1001].zip'
    const command = parseManualInput(`aria2c -o retry.zip '${url}'`)
    expect(command.entries).toEqual([{ url, fileName: 'retry.zip', checksum: '' }])
    expect(command.rangeLimitExceeded).toBe(false)
    const retry = parseUrlDraft(appendLiteralEntries({ text: '', literalUrls: new Set() }, command.entries), [])
    expect(retry.entries).toEqual(command.entries)
    expect(retry.rangeLimitExceeded).toBe(false)
  })

  test('keeps per-item overrides, export names and single-file overrides without cloning options', () => {
    const options: DraftOptions = {
      saveDir: '/dl', segments: 0, cookies: '', referrer: '', proxyUrl: '', userAgent: '', queueId: 'main',
      checksum: 'md5=form', ignoreTlsErrors: false, headers: {}, startPaused: false,
      rename: 'form.zip', httpUser: '', httpPassword: '', saveSiteAuth: false,
    }
    const { entries } = parseManualInput(
      'https://a/[01-02].zip\n  out=same.zip\n  checksum=md5=template\nhttps://a/plain.zip\n  out=dir/plain.zip\n  checksum=md5=aa',
    )
    expect(buildRequests(entries, options).map((item) => [item.url, item.fileName, item.checksum])).toEqual([
      ['https://a/01.zip', '', ''], ['https://a/02.zip', '', ''], ['https://a/plain.zip', 'dir/plain.zip', 'md5=aa'],
    ])
    expect(downloadFileName(entries, options.rename, '', null).override).toBe('')
    const batch = buildBatch(entries, options)
    expect(batch.common.fileName).toBe('')
    expect(batch.common.checksum).toBe('')
    expect(batch.items).toEqual(entries)
    expect(entries.map((item) => batchExportRow(item).name)).toEqual(['01.zip', '02.zip', 'dir/plain.zip'])
    const singleton = parseManualInput('https://a/[001-001].zip\n  out=one.zip\n  checksum=md5=one')
    expect(singleton.entries).toEqual([{ url: 'https://a/001.zip', fileName: 'one.zip', checksum: 'md5=one' }])
    expect(buildRequests(singleton.entries, options)[0].fileName).toBe('form.zip')
    const { override } = downloadFileName(singleton.entries, null, '', null)
    expect(buildRequests(singleton.entries, { ...options, rename: override })[0].fileName).toBe('one.zip')
    expect(buildRequests(singleton.entries, options)[0].checksum).toBe('md5=form')
  })
})
