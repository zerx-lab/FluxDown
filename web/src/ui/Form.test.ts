import { expect, test } from 'bun:test'
import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { OptionGroup } from './Form'

test('option group keeps its height inside a height-limited scrolling column', () => {
  const html = renderToStaticMarkup(createElement(OptionGroup, null, 'row'))
  const classes = html.match(/class="([^"]*)"/)?.[1]?.split(' ') ?? []
  // overflow-hidden drops the automatic minimum height, so flex-shrink would clip the rows (#1533).
  expect(classes).toContain('overflow-hidden')
  expect(classes).toContain('shrink-0')
})
