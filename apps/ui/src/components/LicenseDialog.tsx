import { Ban, CircleCheck, FileText, type LucideIcon } from 'lucide-react'
import { useI18n } from '../lib/i18n.tsx'
import { Dialog } from './Dialog.tsx'

export const REPOSITORY = 'https://github.com/mahmoudps/xpanel'

/** What the license allows and asks, in short, with the notices the AGPL wants an interface to show. NOTICE names this window. */
export function LicenseDialog({ open, onOpenChange }: { readonly open: boolean; readonly onOpenChange: (open: boolean) => void }) {
  const { t } = useI18n()
  const groups: readonly { icon: LucideIcon; tone: string; title: string; items: readonly string[] }[] = [
    { icon: CircleCheck, tone: 'text-ok', title: t('shell.license.may'), items: [t('shell.license.mayRun'), t('shell.license.mayChange'), t('shell.license.mayShare')] },
    { icon: FileText, tone: 'text-accent', title: t('shell.license.must'), items: [t('shell.license.mustKeep'), t('shell.license.mustPublish')] },
    { icon: Ban, tone: 'text-bad', title: t('shell.license.permission'), items: [t('shell.license.permissionName'), t('shell.license.permissionClosed')] },
  ]
  const links = [
    { label: t('shell.license.website'), href: 'https://xpanel.atyaf.co' },
    { label: t('shell.license.sourceCode'), href: REPOSITORY },
    { label: t('shell.license.text'), href: `${REPOSITORY}/blob/main/LICENSE` },
    { label: t('shell.license.commercial'), href: `${REPOSITORY}/blob/main/COMMERCIAL-LICENSE.md` },
  ]
  return (
    <Dialog open={open} onOpenChange={onOpenChange} title={t('shell.license.title')}>
      <div className="grid gap-6">
        <p>{t('shell.license.lead')}</p>
        {groups.map(({ icon: Icon, tone, title, items }) => (
          <section key={title} className="grid grid-cols-[20px_minmax(0,1fr)] gap-x-3 gap-y-2">
            <Icon className={`mt-0.5 size-5 ${tone}`} aria-hidden="true" />
            <h3 className="text-[16px] leading-(--ds-lh-16) font-semibold">{title}</h3>
            <ul className="col-start-2 grid list-disc gap-1 ps-4 text-text-2">
              {items.map(item => <li key={item}>{item}</li>)}
            </ul>
          </section>
        ))}
        <div className="border-t border-line pt-4">
          <p className="text-[13px] leading-(--ds-lh-13) text-muted">{t('shell.license.warranty')}</p>
          <p className="mt-2 flex flex-wrap gap-x-6">
            {links.map(({ label, href }) => (
              <a key={href} href={href} target="_blank" rel="noopener noreferrer" className="inline-flex min-h-11 items-center text-accent underline underline-offset-4">
                {label}<span className="sr-only"> {t('shell.opensInNewTab')}</span>
              </a>
            ))}
          </p>
        </div>
      </div>
    </Dialog>
  )
}
