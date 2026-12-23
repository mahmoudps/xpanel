import { Database, FolderUp, LayoutGrid, Mail, Network, ShieldAlert, type LucideIcon } from 'lucide-react'
import { Field } from '../components/Field.tsx'
import { Select } from '../components/Select.tsx'
import { StatusBadge } from '../components/StatusBadge.tsx'
import { Switch } from '../components/Switch.tsx'
import { loadNamespace, useI18n } from '../lib/i18n.tsx'
import type { Choices, ServiceId, Survey } from './api.ts'
import { StepCard } from './StepCard.tsx'

await loadNamespace('setup')

export const SERVICES: readonly { readonly id: ServiceId; readonly icon: LucideIcon }[] = [
  { id: 'mail', icon: Mail },
  { id: 'mariadb', icon: Database },
  { id: 'dns', icon: Network },
  { id: 'ftp', icon: FolderUp },
  { id: 'modsecurity', icon: ShieldAlert },
]

export function ServicesStep({ survey, choices, onChange, onBack, onNext }: {
  readonly survey: Survey
  readonly choices: Choices
  readonly onChange: (next: Choices) => void
  readonly onBack: () => void
  readonly onNext: () => void
}) {
  const { t } = useI18n()
  return (
    <StepCard icon={LayoutGrid} title={t('setup.services.title')} text={t('setup.services.text')} onBack={onBack} onNext={onNext}>
      <div className="space-y-6">
        <ul className="grid list-none gap-4 p-0 sm:grid-cols-2">
          {SERVICES.map(({ id, icon: Icon }) => {
            const missing = survey.unavailable.includes(id)
            const on = choices[id] && !missing
            return (
              <li key={id} className={`flex min-w-0 items-start gap-3 rounded-control border p-4 transition-colors ${on ? 'border-accent-line bg-accent-soft' : 'border-line bg-surface'}`}>
                <Icon className={`mt-3 size-5 shrink-0 ${on ? 'text-accent' : 'text-muted'}`} aria-hidden="true" />
                <div className="min-w-0 grow">
                  <Switch checked={on} disabled={missing} onCheckedChange={next => onChange({ ...choices, [id]: next })} label={t(`setup.services.${id}.name`)} description={t(missing ? 'setup.services.missing' : `setup.services.${id}.text`)} />
                  {survey.suggested[id] && !missing && <div className="mt-2"><StatusBadge tone="info" label={t('setup.services.suggested')} /></div>}
                </div>
              </li>
            )
          })}
        </ul>
        <div className="grid gap-4 border-t border-line pt-6 sm:grid-cols-2">
          <Field label={t('setup.services.php')} hint={t('setup.services.phpHint')}>
            {({ id, describedBy }) => (
              <Select id={id} ariaDescribedBy={describedBy} value={choices.php} onValueChange={php => onChange({ ...choices, php })} options={survey.phpVersions.map(version => ({ value: version, label: `PHP ${version}`, technical: true }))} />
            )}
          </Field>
          {choices.dns && (
            <Field label={t('setup.services.dnsAddress')} hint={t('setup.services.dnsAddressHint')}>
              {({ id, describedBy }) => (
                <Select id={id} ariaDescribedBy={describedBy} value={choices.dnsAddress} onValueChange={dnsAddress => onChange({ ...choices, dnsAddress })} options={survey.addresses.map(address => ({ value: address, label: address, technical: true }))} />
              )}
            </Field>
          )}
        </div>
        <p className="text-[13px] leading-(--ds-lh-13) text-muted">{t('setup.services.always')}</p>
      </div>
    </StepCard>
  )
}
