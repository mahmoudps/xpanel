import { renderToStaticMarkup } from 'react-dom/server'
import type { ReactNode } from 'react'
import { expect, it } from 'vitest'
import { CodeBlock } from '../components/CodeBlock.tsx'
import { MessageText } from '../components/MessageText.tsx'
import { splitCommand } from '../lib/commands.ts'
import { I18nProvider } from '../lib/i18n.tsx'

const render = (part: ReactNode) => renderToStaticMarkup(<I18nProvider>{part}</I18nProvider>)
const codeOf = (html: string) => /<code[^>]*>(.*?)<\/code>/s.exec(html)?.[1]

const sources: Record<string, string> = import.meta.glob('../**/*.tsx', { query: '?raw', import: 'default', eager: true })

it('parts a message from the command it ends with, and leaves other messages whole', () => {
  expect(splitCommand('Reset it with this command: xpanel-ctl tls access reset')).toEqual({ text: 'Reset it with this command:', command: 'xpanel-ctl tls access reset' })
  expect(splitCommand('شغّل هذا الأمر: \u2066xpanel-ctl status\u2069')).toEqual({ text: 'شغّل هذا الأمر:', command: 'xpanel-ctl status' })
  const root = 'read -rs -p "New root password: " p; printf %s "$p" | xwhmapi root set-password password=@-; unset p'
  expect(splitCommand(`set one here: ${root}`).command).toBe(root)
  const record = '_xpanel-proof.example.com. TXT "xpanel-proof=1f"'
  expect(splitCommand(`add this TXT record: \u2066${record}\u2069`).command).toBe(record)
  for (const message of ['xwhmapi is available only to root', 'systemctl restart nginx failed: exit 1', 'a: b']) {
    expect(splitCommand(message)).toEqual({ text: message })
  }
})

it('shows the command of a message once, in a terminal, without its prompt in the text to copy', () => {
  const html = render(<MessageText message="Run this command: xpanel-ctl status" />)
  expect(html.match(/xpanel-ctl status/g)).toHaveLength(1)
  expect(html).toContain('>Terminal</span>')
  expect(html).toMatch(/<span aria-hidden="true"[^>]*select-none[^>]*>#<\/span>/)
  expect(codeOf(html)).toBe('xpanel-ctl status')
  expect(render(<MessageText message="Nothing to run" />)).toBe('Nothing to run')
})

it('never offers the words for an empty log to copy', () => {
  const html = render(<CodeBlock title="Log" code="" empty="Nothing yet." />)
  expect(html).toContain('Nothing yet.')
  expect(html).not.toContain('<pre')
  expect(html).toMatch(/<button[^>]*disabled/)
})

it('numbers a part of a file from its place and says which lines go out', () => {
  const html = render(<CodeBlock title="Lines 41 to 42 of 90" code={'keep\ntake'} part={{ first: 41, marked: new Set([1]), change: 'out', word: 'goes out:' }} />)
  expect(html).toMatch(/data-line="41"><span>keep/)
  expect(html).toMatch(/data-line="42" data-marked="out"><span><span class="sr-only">goes out: <\/span>take/)
})

it('has one frame for code: only a live terminal and an editor paint their own', () => {
  const own = Object.entries(sources).filter(([path, source]) => !path.includes('.test.') && /<pre\b|\bbg-code\b/.test(source)).map(([path]) => path.replace(/^.*\//, ''))
  expect(own.sort()).toEqual(['CodeBlock.tsx', 'FileManagerPage.tsx', 'TerminalPage.tsx', 'TerminalPage.tsx'])
})
