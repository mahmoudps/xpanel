import { loadNamespace, useI18n } from '../lib/i18n.tsx'
import type { Choices } from './api.ts'

await loadNamespace('setup')

/** The certificate issuer's terms, which only the person at the page can accept. */
export function TermsCheck({ choices, onChange, describedBy }: {
  readonly choices: Choices
  readonly onChange: (choices: Choices) => void
  readonly describedBy?: string
}) {
  const { t } = useI18n()
  return (
    <label className="flex min-h-11 cursor-pointer items-center gap-3 text-[14px] leading-(--ds-lh-14)">
      <input id="setup-terms" type="checkbox" className="size-5 shrink-0 accent-accent" checked={choices.acceptTerms} aria-describedby={describedBy} onChange={event => onChange({ ...choices, acceptTerms: event.target.checked })} />
      <span>{t('setup.name.terms')} <a className="text-accent underline underline-offset-4" href="https://letsencrypt.org/repository/" target="_blank" rel="noopener noreferrer">{t('setup.name.readTerms')}<span className="sr-only"> {t('shell.opensInNewTab')}</span></a></span>
    </label>
  )
}
