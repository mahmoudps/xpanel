import { Check, Copy, FileCode2 } from 'lucide-react'
import { useEffect, useId, useRef, useState } from 'react'
import { useI18n } from '../lib/i18n.tsx'
import { Button } from './Button.tsx'

export interface CodeBlockProps {
  readonly title: string
  readonly language: string
  readonly code: string
  readonly copyable?: boolean
}

export function CodeBlock({ title, language, code, copyable = true }: CodeBlockProps) {
  const { dir, t } = useI18n()
  const heading = useId()
  const [state, setState] = useState<'idle' | 'copying' | 'copied' | 'failed'>('idle')
  // The line break that ends a file starts no line of its own.
  const lines = code.replace(/\n$/, '').split('\n', 1001).length
  const request = useRef(0)

  useEffect(() => {
    if (state !== 'copied') return
    const timer = window.setTimeout(() => setState('idle'), 2400)
    return () => window.clearTimeout(timer)
  }, [state])
  useEffect(() => {
    setState('idle')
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
    <section data-code-block="" dir="ltr" className="min-w-0 max-w-full overflow-hidden rounded-control border border-line bg-code text-code-text">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-2 border-b border-line bg-subtle px-3 py-2 text-text">
        <div className="flex min-w-0 flex-1 flex-wrap items-center gap-x-3 gap-y-1">
          <span lang="en" className="inline-flex items-center gap-2 font-mono text-[13px] font-semibold text-accent">
            <FileCode2 aria-hidden="true" className="size-4 shrink-0" />
            {language}
          </span>
          <span id={heading} dir={dir} className="min-w-0 wrap-anywhere text-[13px] font-medium text-text-2">{title}</span>
        </div>
        {copyable && (
          <Button
            size="sm"
            dir={dir}
            aria-describedby={heading}
            disabled={!code}
            loading={state === 'copying'}
            onClick={copy}
            leadingIcon={state === 'copied' ? <Check className="size-4 text-ok" /> : <Copy className="size-4" />}
          >
            {t(state === 'copied' ? 'apiAccess.copied' : 'apiAccess.copy')}
          </Button>
        )}
      </div>
      {copyable && <span dir={dir} role="status" className="sr-only">{state === 'copied' && t('apiAccess.copied')}</span>}
      {state === 'failed' && (
        <p dir={dir} role="alert" className="bg-warn-soft px-4 py-2 text-[13px] text-warn">{t('apiAccess.copyFailed')}</p>
      )}
      <pre
        role="region"
        aria-labelledby={heading}
        tabIndex={0}
        dir="ltr"
        className="flex max-h-96 min-w-0 overflow-auto p-4 text-start font-mono text-[13px] leading-6 whitespace-pre [overflow-wrap:normal] [tab-size:2] [unicode-bidi:isolate] focus-visible:-outline-offset-2"
      >
        {lines > 1 && lines <= 1000 && (
          <span aria-hidden="true" className="me-4 shrink-0 border-e border-code-muted/30 pe-3 text-end text-code-muted select-none">
            {Array.from({ length: lines }, (_, i) => i + 1).join('\n')}
          </span>
        )}
        <code lang="en" dir="ltr" className="shrink-0 font-mono select-text">{code}</code>
      </pre>
    </section>
  )
}
