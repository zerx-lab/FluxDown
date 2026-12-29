import { describe, expect, test } from 'bun:test'
import { handleCall, handlePost } from './bridge'
import type { BridgeHost } from './bridge'

function host(over: Partial<BridgeHost> = {}) {
  const log: string[] = []
  const value: BridgeHost = {
    identity: 'demo@a',
    privileged: false,
    routes: ['downloads', 'rss', 'webhooks', 'view:panel'],
    call: async (method) => {
      log.push(`call ${method}`)
      return 'ok'
    },
    invoke: async (name) => {
      log.push(`invoke ${name}`)
      return null
    },
    toast: (level, text) => log.push(`toast ${level} ${text}`),
    close: null,
    navigate: (id) => log.push(`navigate ${id}`),
    openUrl: (url) => log.push(`open ${url}`),
    copy: (text) => log.push(`copy ${text}`),
    audit: (action, target, outcome) => log.push(`audit ${action} ${target} ${outcome}`),
    ...over,
  }
  return { value, log }
}

describe('handleCall', () => {
  test('fluxdown.call needs the desktop permission', async () => {
    const { value, log } = host()
    await expect(handleCall(value, 'fluxdown.call', { method: 'daemon.task.list' })).rejects.toThrow('desktop permission')
    expect(log).toEqual(['audit desktop.call daemon.task.list denied'])
  })

  test('privileged calls are limited to daemon.* and agent.*', async () => {
    const { value, log } = host({ privileged: true })
    await expect(handleCall(value, 'fluxdown.call', { method: 'system.shutdown' })).rejects.toThrow('not allowed')
    await expect(handleCall(value, 'fluxdown.call', { method: 'agent.preference.get', params: 'x' })).rejects.toThrow('params')
    expect(await handleCall(value, 'fluxdown.call', { method: 'daemon.task.list', params: {} })).toBe('ok')
    expect(log.filter((line) => line.startsWith('call'))).toEqual(['call daemon.task.list'])
  })

  test('plugin handlers are invocable without permissions; portable calls only in portable views', async () => {
    const { value, log } = host()
    expect(await handleCall(value, 'fluxdown.invoke', { name: 'sync' })).toBeNull()
    expect(log).toContain('invoke sync')
    await expect(handleCall(value, 'portable.image', { id: 'x' })).rejects.toThrow('unknown host call')
    await expect(handleCall(value, 'agent.raw', {})).rejects.toThrow('unknown host call')
  })
})

describe('handlePost', () => {
  test('openUrl only accepts http, https and mailto', () => {
    const { value, log } = host()
    for (const url of ['javascript:alert(1)', 'file:///etc/passwd', 'data:text/html,x', 'fluxdown://open', 'not a url']) {
      expect(() => handlePost(value, 'fluxdown.openUrl', { url })).toThrow()
    }
    for (const url of ['https://example.com/a', 'HTTP://example.com', 'mailto:a@example.com']) handlePost(value, 'fluxdown.openUrl', { url })
    expect(log).toEqual(['open https://example.com/a', 'open http://example.com/', 'open mailto:a@example.com'])
  })

  test('navigate accepts only declared routes and maps plugin views', () => {
    const { value, log } = host()
    for (const target of ['settings', 'view:other', 'plugin:demo@b:panel']) {
      expect(() => handlePost(value, 'fluxdown.navigate', { target })).toThrow('unknown target')
    }
    handlePost(value, 'fluxdown.navigate', { target: 'rss' })
    handlePost(value, 'fluxdown.navigate', { target: 'view:panel' })
    expect(log).toEqual(['navigate rss', 'navigate plugin:demo@a:panel'])
  })

  test('toast, copy and close', () => {
    let closed = 0
    const { value, log } = host({ close: () => (closed += 1) })
    handlePost(value, 'fluxdown.toast', { level: 'constructor', text: 'hi' })
    handlePost(value, 'fluxdown.copy', { text: 'clip' })
    handlePost(value, 'fluxdown.close', null)
    expect(() => handlePost(value, 'fluxdown.copy', { text: 1 })).toThrow()
    expect(log).toEqual(['toast info hi', 'copy clip'])
    expect(closed).toBe(1)
  })
})
