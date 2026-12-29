import { expect, test } from 'bun:test'
import { frameCsp, pluginCapabilities, requiredSides } from './runtime'

const BASE = 'http://127.0.0.1:17800/plugin-ui/'

test('CSP limits connections to the runtime and declared hosts', () => {
  const csp = frameCsp(BASE, ['api.example.com', '*.cdn.example.com:8443', "x.com; script-src *", "'unsafe-eval'", 'http://evil'])
  const directives = new Map(csp.split('; ').map((item) => [item.slice(0, item.indexOf(' ')), item.slice(item.indexOf(' ') + 1)]))
  expect(directives.get('default-src')).toBe("'none'")
  expect(directives.get('script-src')).toBe(`${BASE} blob: 'wasm-unsafe-eval'`)
  expect(directives.get('connect-src')?.split(' ')).toEqual([
    BASE,
    'blob:',
    'https://api.example.com:*',
    'http://api.example.com:*',
    'wss://api.example.com:*',
    'ws://api.example.com:*',
    'https://*.cdn.example.com:8443',
    'http://*.cdn.example.com:8443',
    'wss://*.cdn.example.com:8443',
    'ws://*.cdn.example.com:8443',
  ])
  expect(frameCsp(BASE, [])).toContain(`connect-src ${BASE} blob:;`)
})

test('app bundles preload exactly the sides their imports need', () => {
  const imports = {
    'nsh/base': { Button: ['button'], Tabs: ['tabs'], Table: ['table', 'core'] },
    nsh: { Image: ['imagesize'] },
    crypto: { '*': ['crypto'] },
  }
  const sides = (...scripts: string[]) => requiredSides(scripts, imports).sort()
  expect(sides(`import { Button as B, Table } from "nsh/base";\nimport { View } from "nsh";`)).toEqual(['button', 'core', 'table'])
  expect(sides(`import hash from "node:crypto";`, `export { Image } from 'nsh'`)).toEqual(['crypto', 'imagesize'])
  expect(sides(`import * as base from "nsh/base"`)).toEqual(['button', 'core', 'table', 'tabs'])
  expect(sides(`const load = () => import("nsh/base")`)).toEqual(['button', 'core', 'table', 'tabs'])
  expect(sides(`// import { Button } from "nsh/base"\nconst text = 'import { Tabs } from "nsh/base"'; import "nsh/base"`)).toEqual([])
})

test('clipboard capability is only granted with the desktop permission', () => {
  expect(JSON.parse(pluginCapabilities([], false))).toMatchObject({ clipboard: false, host: ['fluxdown.*'], openUrl: false })
  expect(JSON.parse(pluginCapabilities(['a.com'], true))).toMatchObject({ clipboard: true, network: { hosts: ['a.com'] } })
})
