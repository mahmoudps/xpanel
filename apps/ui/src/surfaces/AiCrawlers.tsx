import { Bdi } from '../components/Bdi.tsx'
import { CodeBlock } from '../components/CodeBlock.tsx'
import { loadNamespace, useI18n } from '../lib/i18n.tsx'

await loadNamespace('aiCrawlers')

/** The crawlers the server knows, as every protection reply carries them. */
export interface AiCrawlerList {
  readonly blocked: readonly { readonly name: string; readonly operator: string; readonly page: string | null }[]
  /** Names that only stand in robots.txt: their operators read the pages with their search crawler. */
  readonly robotsOnly: readonly string[]
}

/** Whom the block turns away, and what it cannot do. */
export function AiCrawlerNames({ list }: { readonly list: AiCrawlerList }) {
  const { t } = useI18n()
  return (
    <div className="space-y-6 text-[14px] leading-(--ds-lh-14)">
      <div className="space-y-3">
        <h3 className="font-semibold text-text">{t('aiCrawlers.turnedAway')}</h3>
        <ul className="grid gap-x-6 gap-y-2 @min-[28rem]/crawlers:grid-cols-2">
          {list.blocked.map(one => (
            <li key={one.name} className="min-w-0 wrap-anywhere">
              {one.page
                ? <a className="text-accent underline underline-offset-4" href={one.page} target="_blank" rel="noopener noreferrer"><Bdi>{one.name}</Bdi></a>
                : <Bdi>{one.name}</Bdi>}
              {' '}<Bdi className="text-text-2">{one.operator}</Bdi>
            </li>
          ))}
        </ul>
        <p className="text-text-2">{t('aiCrawlers.limits')}</p>
      </div>
      <div className="space-y-3">
        <h3 className="font-semibold text-text">{t('aiCrawlers.askOnly')}</h3>
        <p className="text-text-2">{t('aiCrawlers.askOnlyHint')}</p>
        <CodeBlock title="robots.txt" wrap code={list.robotsOnly.map(name => `User-agent: ${name}\n`).join('') + 'Disallow: /\n'} />
      </div>
    </div>
  )
}
