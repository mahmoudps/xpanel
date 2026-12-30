import { Check, Copy, FileCode2, SquareTerminal } from 'lucide-react'
import { useEffect, useId, useRef, useState } from 'react'
import { isCommand } from '../lib/commands.ts'
import { useI18n } from '../lib/i18n.tsx'
import { Button } from './Button.tsx'

export interface CodeBlockProps {
  readonly code: string
  /** What the block holds; without it the block names its kind. */
  readonly title?: string
  readonly language?: string
  readonly copyable?: boolean
  /** Breaks long lines instead of scrolling sideways: for prose and logs. A command always wraps. */
  readonly wrap?: boolean
  /** Shown while there is no code. It is never copied. */
  readonly empty?: string
  /** Keeps the end in sight while the text grows, until the reader scrolls up. */
  readonly follow?: boolean
  /** Some lines of a longer file: where they begin, and those that a change takes out or puts in, counted from 0. */
  readonly part?: {
    readonly first: number
    readonly marked: ReadonlySet<number>
    readonly change: 'in' | 'out'
    /** What a screen reader says before a marked line. */
    readonly word: string
  }
}

const SHELL = /^(bash|sh)$/
const languageOf = (code: string) => (isCommand(code) ? 'bash' : /^SET /.test(code) ? 'SQL' : '')

export function CodeBlock({ title, code, language = languageOf(code), copyable = true, wrap, empty, follow = false, part }: CodeBlockProps) {
  const { dir, t } = useI18n()
  const heading = useId()
  const [state, setState] = useState<'idle' | 'copying' | 'copied' | 'failed'>('idle')
  const shell = SHELL.test(language)
  const wraps = wrap ?? shell
  const Icon = shell ? SquareTerminal : FileCode2
  // Each line keeps its line break; the one that ends a file starts no line of its own.
  const lines = code.split(/(?<=\n)/, 1001)
  const numbered = part !== undefined || (!shell && lines.length > 1 && lines.length <= 1000)
  const first = part?.first ?? 1
  const request = useRef(0)
  const view = useRef<HTMLPreElement>(null)
  const following = useRef(follow)

  useEffect(() => {
    if (state !== 'copied') return
    const timer = window.setTimeout(() => setState('idle'), 2400)
    return () => window.clearTimeout(timer)
  }, [state])
  useEffect(() => {
    setState('idle')
    if (view.current && following.current) view.current.scrollTop = view.current.scrollHeight
    return () => { request.current += 1 }
  }, [code])

  async function copy() {
    const current = ++request.current
    setState('copying')
    try {
      await navigator.clipboard.writeText(code)
      if (request.current === current) setState('copied')
    } catch {
      if (request.current === current) setState('failed')
    }
  }

  return (
    <section data-code-block="" dir="ltr" className="min-w-0 max-w-full overflow-hidden rounded-control border border-code-text/15 bg-code text-start text-code-text">
      <div dir={dir} className="flex min-h-10 items-center gap-x-3 border-b border-code-text/15 bg-code-text/8 ps-4 pe-1">
        <Icon aria-hidden="true" className="size-4 shrink-0 text-code-muted" />
        <div className="flex min-w-0 flex-1 flex-wrap items-baseline gap-x-2 py-2 text-[13px] leading-(--ds-lh-13)">
          <span id={heading} className="min-w-0 font-medium wrap-anywhere">
            {title ?? t(shell ? 'codeBlock.terminal' : language ? 'codeBlock.code' : 'codeBlock.details')}
          </span>
          {language && !shell && <bdi lang="en" dir="ltr" className="font-mono text-[12px] text-code-muted">{language}</bdi>}
        </div>
        {copyable && (
          <Button
            variant="ghost"
            size="sm"
            className="shrink-0"
            aria-describedby={heading}
            disabled={!code}
            loading={state === 'copying'}
            onClick={copy}
            leadingIcon={state === 'copied' ? <Check className="size-4" /> : <Copy className="size-4" />}
          >
            {t(state === 'copied' ? 'apiAccess.copied' : 'apiAccess.copy')}
          </Button>
        )}
      </div>
      {copyable && <span dir={dir} role="status" className="sr-only">{state === 'copied' && t('apiAccess.copied')}</span>}
      {state === 'failed' && (
        <p dir={dir} role="alert" className="border-b border-code-text/15 px-4 py-2 text-[13px] leading-(--ds-lh-13)">{t('apiAccess.copyFailed')}</p>
      )}
      {!code && empty ? (
        <p dir={dir} className="px-4 py-3 text-[13px] leading-(--ds-lh-13) text-code-muted">{empty}</p>
      ) : (
        <pre
          ref={view}
          role="region"
          aria-labelledby={heading}
          tabIndex={0}
          dir="ltr"
          onScroll={follow ? ({ currentTarget: { scrollHeight, scrollTop, clientHeight } }) => {
            following.current = scrollHeight - scrollTop - clientHeight < 16
          } : undefined}
          className={`flex ${part ? '@min-[50rem]/page:max-h-96' : 'max-h-96'} min-w-0 overflow-auto px-4 py-3 text-start font-mono text-[13px] leading-6 [tab-size:2] [unicode-bidi:isolate] focus-visible:-outline-offset-2 ${wraps ? 'whitespace-pre-wrap wrap-anywhere' : 'whitespace-pre [overflow-wrap:normal]'}`}
        >
          {shell && <span aria-hidden="true" className="me-3 shrink-0 text-code-muted select-none">{isCommand(code) ? '#' : '$'}</span>}
          <code lang="en" dir="ltr" className={`font-mono select-text ${wraps ? 'min-w-0 flex-1' : 'shrink-0'} ${numbered ? 'ds-code-lines' : ''}`.trim()}>
            {!numbered ? code : lines.map((line, index) => {
              const marked = part?.marked.has(index)
              return (
                <span key={index} data-line={first + index} data-marked={marked ? part?.change : undefined}>
                  <span>{marked && <span className="sr-only">{part?.word} </span>}{line}</span>
                </span>
              )
            })}
          </code>
        </pre>
      )}
    </section>
  )
}
