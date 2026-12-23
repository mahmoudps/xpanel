import { ArrowDownToLine, Check, Copy, SquareTerminal } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { Button } from '../components/Button.tsx'
import { formatNumber } from '../lib/formatters.ts'
import { loadNamespace, useI18n } from '../lib/i18n.tsx'
import type { LogLine } from './api.ts'

await loadNamespace('setup')

const kindOf = (text: string) => {
  if (/^(==>|\[\d+b?\/\d+\])/.test(text)) return 'stage'
  if (/^(ERROR|E:|FAIL|[A-Z_]+_FAILED:)/.test(text)) return 'bad'
  if (/^(WARNING|W:)/.test(text)) return 'warn'
  return undefined
}

/** The installer's own output as it is written. It follows the last line until the reader scrolls up. */
export function Terminal({ lines, className = '' }: { readonly lines: readonly LogLine[]; readonly className?: string }) {
  const { t, dir, locale } = useI18n()
  const view = useRef<HTMLDivElement>(null)
  const [following, setFollowing] = useState(true)
  const above = useRef(0)
  const [copied, setCopied] = useState(false)

  useEffect(() => {
    const box = view.current
    if (following && box) box.scrollTop = box.scrollHeight
  }, [lines, following])
  useEffect(() => {
    if (!copied) return
    const timer = window.setTimeout(() => setCopied(false), 2400)
    return () => window.clearTimeout(timer)
  }, [copied])

  return (
    <section dir="ltr" aria-label={t('setup.log.title')} className={`flex min-w-0 flex-col overflow-hidden rounded-card border border-line ${className}`.trim()}>
      <header dir={dir} className="flex flex-wrap items-center gap-x-3 gap-y-2 border-b border-line bg-subtle px-4 py-2">
        <SquareTerminal className="size-4 shrink-0 text-accent" aria-hidden="true" />
        <h3 className="text-[14px] leading-(--ds-lh-14) font-semibold text-text">{t('setup.log.title')}</h3>
        <span className="text-[13px] leading-(--ds-lh-13) text-muted tabular-nums">{t('setup.log.count', { count: lines.length, shown: formatNumber(lines.length, locale) })}</span>
        <span className="ms-auto flex flex-wrap gap-2">
          {!following && (
            <Button size="sm" onClick={() => setFollowing(true)} leadingIcon={<ArrowDownToLine className="size-4" />}>{t('setup.log.follow')}</Button>
          )}
          <Button
            size="sm"
            variant="ghost"
            disabled={lines.length === 0}
            onClick={() => { void navigator.clipboard.writeText(lines.map(line => line.text).join('\n')).then(() => setCopied(true), () => undefined) }}
            leadingIcon={copied ? <Check className="size-4 text-ok" /> : <Copy className="size-4" />}
          >
            {t(copied ? 'setup.log.copied' : 'setup.log.copy')}
          </Button>
        </span>
      </header>
      <div
        ref={view}
        role="log"
        aria-live="off"
        tabIndex={0}
        aria-label={t('setup.log.title')}
        onScroll={event => {
          // New lines move the end away without a scroll: only a move up by the reader stops the following.
          const { scrollTop, scrollHeight, clientHeight } = event.currentTarget
          if (scrollHeight - scrollTop - clientHeight < 48) setFollowing(true)
          else if (scrollTop < above.current) setFollowing(false)
          above.current = scrollTop
        }}
        className="setup-terminal min-h-0 grow overflow-auto px-4 py-3"
      >
        {lines.length === 0 && <p className="setup-terminal__number">{t('setup.log.empty')}</p>}
        {lines.map(line => (
          <div key={line.n} data-kind={kindOf(line.text)} className="setup-terminal__line grid grid-cols-[5ch_minmax(0,1fr)] gap-3">
            <span aria-hidden="true" className="setup-terminal__number text-end">{line.n}</span>
            <span>{line.text}</span>
          </div>
        ))}
      </div>
    </section>
  )
}
