import { readdirSync, readFileSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { expect, it } from 'vitest'

const source = resolve(import.meta.dirname, '..')
const read = (path: string) => readFileSync(join(source, path), 'utf8')

it('keeps no design token that nothing uses', () => {
  const css = read('tokens/tokens.css')
  const code = readdirSync(source, { recursive: true, encoding: 'utf8' })
    .filter(path => /\.(?:css|tsx?)$/.test(path) && !path.startsWith('__tests__')).map(read).join('\n')
  const theme = css.slice(css.indexOf('@theme inline {'), css.indexOf('\n}', css.indexOf('@theme inline {')))
  const names = [...new Set(Array.from(css.matchAll(/^\s*--([a-z0-9-]+):/gm), ([, name = '']) => name))]
  // A Tailwind name is used through its utilities (`bg-nav-line`, `rounded-card`), any other through `var()` or `-(--name)`.
  // Tailwind itself sets the page in `font-sans`.
  const unused = names.filter(name => name !== 'font-sans').filter(name => theme.includes(` --${name}:`)
    ? !new RegExp(`[a-z]-${name.slice(name.indexOf('-') + 1)}(?![\\w-])`).test(code.replaceAll(/--[\w-]+/g, ''))
    : !new RegExp(`\\(--${name}(?![\\w-])`).test(code))
  expect(names.length).toBeGreaterThan(50)
  expect(unused).toEqual([])
})
