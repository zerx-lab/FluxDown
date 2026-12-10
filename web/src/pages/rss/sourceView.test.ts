import { describe, expect, test } from 'bun:test'
import type { RssSourceDto } from '../../lib/rpc'
import { DEFAULT_RSS_VIEW_PREFS, parseRssViewPrefs, visibleSources } from './sourceView'

function sample(overrides: Partial<RssSourceDto> & { sourceId: string; url: string }): RssSourceDto {
  return {
    providerId: 'rss',
    providerConfig: '',
    name: '',
    enabled: true,
    autoDownload: true,
    startPaused: false,
    queueId: '',
    saveDir: '',
    intervalMinutes: 30,
    includePattern: '',
    excludePattern: '',
    useRegex: false,
    smartEpisode: false,
    sizeMinBytes: 0,
    sizeMaxBytes: 0,
    sendReferer: true,
    notifyOnDownload: true,
    maxPerFetch: 20,
    cookies: '',
    userAgent: '',
    proxyUrl: '',
    lastFetchAt: 0,
    lastSuccessAt: 0,
    lastError: '',
    failCount: 0,
    seeded: false,
    position: 0,
    updatedAt: 0,
    unreadCount: 0,
    ...overrides,
  }
}

describe('visibleSources', () => {
  test('matches name and url case-insensitively and applies status filter', () => {
    const sources = [
      sample({ sourceId: '1', name: 'Anime Weekly', url: 'https://sub.example.com/a', unreadCount: 3 }),
      sample({ sourceId: '2', name: '', url: 'https://RUST-lang.org/feed.xml', lastError: '502' }),
      sample({ sourceId: '3', name: 'Podcast', url: 'https://audio.test/rss', enabled: false, unreadCount: 1 }),
    ]
    expect(visibleSources(sources, '  rust-lang ', 'all', 'manual', 'asc').map((s) => s.sourceId)).toEqual(['2'])
    expect(visibleSources(sources, '', 'unread', 'manual', 'asc').map((s) => s.sourceId)).toEqual(['1', '3'])
    expect(visibleSources(sources, '', 'failing', 'manual', 'asc').map((s) => s.sourceId)).toEqual(['2'])
    expect(visibleSources(sources, '', 'disabled', 'manual', 'asc').map((s) => s.sourceId)).toEqual(['3'])
  })

  test('sorts by name, updatedAt, lastFetchAt, unreadCount and keeps missing timestamps last', () => {
    const sources = [
      sample({ sourceId: '1', name: 'charlie', url: 'https://c', unreadCount: 1, updatedAt: 0, lastFetchAt: 100 }),
      sample({ sourceId: '2', name: 'Alpha', url: 'https://a', unreadCount: 5, updatedAt: 200, lastFetchAt: 0 }),
      sample({ sourceId: '3', name: '', url: 'https://beta.test', unreadCount: 0, updatedAt: 300, lastFetchAt: 500 }),
    ]
    expect(visibleSources(sources, '', 'all', 'name', 'asc').map((s) => s.sourceId)).toEqual(['2', '3', '1'])
    expect(visibleSources(sources, '', 'all', 'updatedAt', 'desc').map((s) => s.sourceId)).toEqual(['3', '2', '1'])
    expect(visibleSources(sources, '', 'all', 'updatedAt', 'asc').map((s) => s.sourceId)).toEqual(['2', '3', '1'])
    expect(visibleSources(sources, '', 'all', 'lastFetchAt', 'desc').map((s) => s.sourceId)).toEqual(['3', '1', '2'])
    expect(visibleSources(sources, '', 'all', 'unreadCount', 'desc').map((s) => s.sourceId)).toEqual(['2', '1', '3'])
  })

  test('parses view prefs with safe defaults', () => {
    expect(parseRssViewPrefs(null)).toEqual(DEFAULT_RSS_VIEW_PREFS)
    expect(parseRssViewPrefs({ sourceSort: 'updatedAt' })).toEqual({
      sourceSort: 'updatedAt',
      sourceSortDir: 'desc',
      itemsOldestFirst: false,
    })
    expect(parseRssViewPrefs({ sourceSort: 'name', sourceSortDir: 'desc', itemsOldestFirst: true })).toEqual({
      sourceSort: 'name',
      sourceSortDir: 'desc',
      itemsOldestFirst: true,
    })
  })
})
