import { RefreshCw, Settings2 } from 'lucide-react'
import { useState } from 'react'
import { Button } from '../../../components/Button.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Form } from '../../../components/Form.tsx'
import { LiveFormNotice } from '../../../components/LiveFormNotice.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { OptionCards } from '../../../components/OptionCards.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge, type StatusTone } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { CodeBlock } from '../../../components/CodeBlock.tsx'
import { ApiError, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { formatDateTime } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { getErrorDetail, LtrCode } from './shared.tsx'
import './messages.ts'

export const MAIL_DOMAINS = '/api/account/mailx/domains'
const DAY = 86_400
const HOLDS = [1, 7, 30, 180, 365] as const

type Mode = 'none' | 'testing' | 'enforce'

interface ServerCheck {
  readonly name: string
  readonly named: boolean
  readonly greeting: 'trusted' | 'untrusted' | 'no_tls' | 'unreachable'
}

interface PolicyCheck {
  readonly ok: boolean
  readonly record: 'ok' | 'older' | 'missing' | 'unknown'
  readonly file: 'ok' | 'differs' | 'no_address' | 'missing' | 'unreachable'
  readonly servers: readonly ServerCheck[]
  readonly checkedAt: string
}

export interface MailDomainRow {
  readonly domain: string
  readonly mailboxes: number
  readonly mail: 'here' | 'elsewhere' | 'none'
  readonly zone: string | null
  readonly servers: readonly string[]
  readonly mode: Mode
  readonly maxAge: number
  readonly ends: number | null
  readonly reports: boolean
  readonly reportAddress: string
  readonly footer: { readonly enabled: boolean; readonly text: string }
  readonly records: readonly { readonly name: string; readonly type: string; readonly value: string }[]
  readonly certificate: boolean | null
  readonly check: PolicyCheck | null
}

export interface MailDomainsView {
  readonly revision: string
  readonly domains: readonly MailDomainRow[]
  readonly limits: { readonly minAge: number; readonly maxAge: number; readonly footer: number }
}

const MODE_TONE: Record<Mode, StatusTone> = { none: 'neutral', testing: 'info', enforce: 'ok' }

/** The settings of each domain's mail: who may send to it unencrypted, the reports, and the footer. */
export function MailProtection() {
  const { t } = useI18n()
  const [open, setOpen] = useState<string | null>(null)
  const { data, loading, error, reload } = useLiveResource(signal =>
    apiGet<MailDomainsView>(MAIL_DOMAINS, { signal }))
  if (loading) return <TableSkeleton rows={4} columns={4} />
  if (error instanceof ApiError && error.hostGated) return <LiveReadState state="host-gated" detail={error.message} />
  if (error || !data) return <ErrorState message={error?.message ?? t('states.errorDefaultBody')} onRetry={reload} />

  const active = data.domains.find(row => row.domain === open)
  const onOff = (on: boolean) => (
    <StatusBadge tone={on ? 'ok' : 'neutral'} label={t(on ? 'common.enabled' : 'common.disabled')} />
  )
  const columns: DataTableColumn<MailDomainRow>[] = [
    {
      id: 'domain', header: t('xpanelEmail.common.domain'), mobileRole: 'primary', sortValue: row => row.domain,
      cell: row => <LtrCode className="font-medium wrap-anywhere">{row.domain}</LtrCode>,
    },
    {
      id: 'policy', header: t('xpanelEmail.mailProtection.encryptedDelivery'), mobileRole: 'metric', sortValue: row => row.mode,
      cell: row => row.mode !== 'none' && row.check && !row.check.ok
        ? <StatusBadge tone={row.mode === 'enforce' ? 'bad' : 'warn'} label={t('xpanelEmail.mailProtection.needsAttention')} />
        : <StatusBadge tone={MODE_TONE[row.mode]} label={t(`xpanelEmail.mailProtection.mode.${row.mode}`)} />,
    },
    { id: 'reports', header: t('xpanelEmail.mailProtection.reports'), cell: row => onOff(row.reports) },
    { id: 'footer', header: t('xpanelEmail.mailProtection.footer'), cell: row => onOff(row.footer.enabled) },
  ]
  return (
    <>
      <DataTable
        rows={data.domains}
        columns={columns}
        getRowId={row => row.domain}
        searchable={data.domains.length > 10}
        searchPlaceholder={t('xpanelEmail.deliverability.searchDomains')}
        scrollRegionLabel={t('xpanelEmail.mailProtection.title')}
        emptyTitle={t('xpanelEmail.common.noHostedDomains')}
        rowActions={[{
          id: 'settings',
          action: row => (
            <Button size="sm" leadingIcon={<Settings2 className="size-4" aria-hidden="true" />}
              aria-label={t('xpanelEmail.mailProtection.settingsOf', { domain: row.domain })}
              onClick={() => setOpen(row.domain)}>{t('xpanelEmail.mailProtection.settings')}</Button>
          ),
        }]}
      />
      {active && (
        <Settings key={active.domain} row={active} view={data} onClose={() => setOpen(null)} onChanged={reload} />
      )}
    </>
  )
}

interface Values {
  readonly mode: Mode
  readonly maxAge: string
  readonly servers: string
  readonly reports: boolean
  readonly footerOn: boolean
  readonly footerText: string
}

function valuesOf(row: MailDomainRow): Values {
  return {
    mode: row.mode, maxAge: String(row.maxAge), servers: row.servers.join('\n'), reports: row.reports,
    footerOn: row.footer.enabled, footerText: row.footer.text,
  }
}

/** Only what was changed is sent, so a part that is refused elsewhere does not stop the others. */
export function changeOf(row: MailDomainRow, next: Values) {
  const was = valuesOf(row)
  const tls = next.mode !== was.mode || (next.mode !== 'none' && (next.maxAge !== was.maxAge || next.servers !== was.servers))
  const footer = next.footerOn !== was.footerOn || next.footerText !== was.footerText
  return {
    domain: row.domain,
    ...(tls && {
      tls: next.mode === 'none' ? { mode: next.mode } : {
        mode: next.mode, maxAge: Number(next.maxAge),
        ...(!row.zone && { mx: next.servers.split(/[\s,]+/).filter(Boolean) }),
      },
    }),
    ...(next.reports !== was.reports && { reports: next.reports }),
    ...(footer && { footer: { enabled: next.footerOn, text: next.footerText } }),
  }
}

function Settings({ row, view, onClose, onChanged }: {
  readonly row: MailDomainRow
  readonly view: MailDomainsView
  readonly onClose: () => void
  readonly onChanged: () => Promise<void> | void
}) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const form = useLiveForm<Values>(valuesOf(row), valuesOf(row))
  const { values, set } = form
  const [saving, setSaving] = useState(false)
  const [checking, setChecking] = useState(false)
  const [problem, setProblem] = useState<string | null>(null)
  const change = changeOf(row, values)
  const dirty = Object.keys(change).length > 1
  const holds = [...new Set([...HOLDS.map(days => days * DAY), row.maxAge])].sort((a, b) => a - b)

  const save = async () => {
    setSaving(true)
    setProblem(null)
    try {
      await apiPut(MAIL_DOMAINS, { ...change, expectedRevision: view.revision })
      form.markSaved()
      pushToast({ tone: 'ok', title: t('xpanelEmail.mailProtection.saved') })
      await onChanged()
    } catch (err) {
      setProblem(getErrorDetail(err, t('states.errorDefaultBody')).message)
    } finally {
      setSaving(false)
    }
  }
  const check = async () => {
    setChecking(true)
    setProblem(null)
    try {
      await apiPost(`${MAIL_DOMAINS}/check`, { domain: row.domain })
      await onChanged()
    } catch (err) {
      setProblem(getErrorDetail(err, t('states.errorDefaultBody')).message)
    } finally {
      setChecking(false)
    }
  }

  return (
    <Drawer
      open
      onOpenChange={next => { if (!next) onClose() }}
      title={t('xpanelEmail.mailProtection.title')}
      description={<LtrCode className="wrap-anywhere">{row.domain}</LtrCode>}
      footer={(
        <>
          <Button onClick={onClose} disabled={saving}>{t('common.cancel')}</Button>
          <Button variant="primary" type="submit" form="mail-protection" loading={saving} disabled={!dirty}>{t('common.save')}</Button>
        </>
      )}
    >
      <Form id="mail-protection" className="space-y-8" onSubmit={() => void save()}>
        <LiveFormNotice form={form} />
        {problem && <p role="alert" className="text-bad wrap-anywhere">{problem}</p>}

        <section className="ds-form">
          <div className="space-y-1">
            <h3 className="font-semibold">{t('xpanelEmail.mailProtection.encryptedDelivery')}</h3>
            <p className="text-[13px] leading-(--ds-lh-13) text-text-2">{t('xpanelEmail.mailProtection.encryptedDeliveryNote')}</p>
          </div>
          <OptionCards<Mode>
            legend={t('xpanelEmail.mailProtection.whenEncryptionFails')}
            value={values.mode}
            onChange={mode => set('mode', mode)}
            options={(['none', 'testing', 'enforce'] as const).map(mode => ({
              value: mode,
              title: t(`xpanelEmail.mailProtection.mode.${mode}`),
              note: t(`xpanelEmail.mailProtection.modeNote.${mode}`),
              disabled: mode === 'enforce' && row.mode === 'none',
            }))}
          />
          {row.ends && row.mode === 'none' && (
            <p className="text-[13px] leading-(--ds-lh-13) text-text-2">
              {t('xpanelEmail.mailProtection.endsAt')} <LtrCode>{formatDateTime(new Date(row.ends * 1000), locale)}</LtrCode>
            </p>
          )}
          {values.mode !== 'none' && (
            <>
              <Field label={t('xpanelEmail.mailProtection.holdsFor')} hint={t('xpanelEmail.mailProtection.holdsForNote')}>
                {({ id }) => (
                  <Select id={id} value={values.maxAge} onValueChange={value => set('maxAge', value)}
                    options={holds.map(seconds => ({
                      value: String(seconds),
                      label: t('xpanelEmail.mailProtection.days', { count: Math.round(seconds / DAY) }),
                    }))} />
                )}
              </Field>
              {!row.zone && (
                <Field label={t('xpanelEmail.mailProtection.mailServers')} required hint={t('xpanelEmail.mailProtection.mailServersNote')}>
                  {({ id, describedBy }) => (
                    <textarea id={id} aria-describedby={describedBy} rows={3} dir="ltr" className="ds-input font-mono"
                      placeholder="mail.example.com" value={values.servers} onChange={event => set('servers', event.target.value)} />
                  )}
                </Field>
              )}
            </>
          )}
          {row.mode !== 'none' && <PolicyState row={row} checking={checking} onCheck={() => void check()} />}
        </section>

        <section className="ds-form">
          <div className="space-y-1">
            <h3 className="font-semibold">{t('xpanelEmail.mailProtection.reports')}</h3>
            <p className="text-[13px] leading-(--ds-lh-13) text-text-2">{t('xpanelEmail.mailProtection.reportsNote')}</p>
          </div>
          <Switch
            checked={values.reports}
            onCheckedChange={on => set('reports', on)}
            disabled={row.mail !== 'here' && !row.reports}
            label={t('xpanelEmail.mailProtection.collectReports')}
            description={row.mail === 'here' ? undefined : t('xpanelEmail.mailProtection.reportsNeedMailbox')}
          />
          {row.reports && (
            <p className="text-[13px] leading-(--ds-lh-13) text-text-2">
              {t('xpanelEmail.mailProtection.reportsArriveAt')} <LtrCode className="wrap-anywhere">{row.reportAddress}</LtrCode>
            </p>
          )}
        </section>

        <section className="ds-form">
          <div className="space-y-1">
            <h3 className="font-semibold">{t('xpanelEmail.mailProtection.footer')}</h3>
            <p className="text-[13px] leading-(--ds-lh-13) text-text-2">{t('xpanelEmail.mailProtection.footerNote')}</p>
          </div>
          <Switch checked={values.footerOn} onCheckedChange={on => set('footerOn', on)} label={t('xpanelEmail.mailProtection.addFooter')} />
          {(values.footerOn || values.footerText) && (
            <Field label={t('xpanelEmail.mailProtection.footerText')} required={values.footerOn}
              hint={t('xpanelEmail.mailProtection.footerLimit', { count: view.limits.footer })}>
              {({ id, describedBy }) => (
                <textarea id={id} aria-describedby={describedBy} rows={5} dir="auto" className="ds-input" maxLength={view.limits.footer}
                  value={values.footerText} onChange={event => set('footerText', event.target.value)} />
              )}
            </Field>
          )}
        </section>

        {row.records.length > 0 && (
          <section className="ds-form">
            <div className="space-y-1">
              <h3 className="font-semibold">{t('xpanelEmail.mailProtection.recordsToAdd')}</h3>
              <p className="text-[13px] leading-(--ds-lh-13) text-text-2">{t('xpanelEmail.mailProtection.recordsToAddNote')}</p>
            </div>
            {row.records.map(record => (
              <CodeBlock key={record.name + record.type} title={`${record.type} ${record.name}`} language={record.type} wrap code={record.value} />
            ))}
          </section>
        )}
      </Form>
    </Drawer>
  )
}

/** What a sending server found at the last look. */
function PolicyState({ row, checking, onCheck }: {
  readonly row: MailDomainRow
  readonly checking: boolean
  readonly onCheck: () => void
}) {
  const { locale, t } = useI18n()
  const said = row.check
  const lines: { id: string; name: string; ltr?: boolean; ok: boolean; words: string }[] = [
    {
      id: 'certificate', name: t('xpanelEmail.mailProtection.certificate'), ok: row.certificate === true,
      words: t(row.certificate ? 'xpanelEmail.mailProtection.certificateReady' : 'xpanelEmail.mailProtection.certificateMissing'),
    },
  ]
  if (said) {
    lines.push(
      { id: 'record', name: t('xpanelEmail.mailProtection.dnsRecord'), ok: said.record === 'ok', words: t(`xpanelEmail.mailProtection.record.${said.record}`) },
      { id: 'file', name: t('xpanelEmail.mailProtection.policyFile'), ok: said.file === 'ok', words: t(`xpanelEmail.mailProtection.file.${said.file}`) },
      ...said.servers.map(server => ({
        id: server.name, name: server.name, ltr: true, ok: server.named && server.greeting === 'trusted',
        words: t(server.named ? `xpanelEmail.mailProtection.server.${server.greeting}` : 'xpanelEmail.mailProtection.server.unnamed'),
      })),
    )
    if (!said.servers.length) {
      lines.push({ id: 'servers', name: t('xpanelEmail.mailProtection.mailServers'), ok: false, words: t('xpanelEmail.mailProtection.noServers') })
    }
  }
  return (
    <div className="space-y-3">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <p className="text-[13px] leading-(--ds-lh-13) text-text-2" role="status">
          {said
            ? <>{t('xpanelEmail.deliverability.checkedP')} <LtrCode>{formatDateTime(said.checkedAt, locale)}</LtrCode></>
            : t('xpanelEmail.mailProtection.notChecked')}
        </p>
        <Button size="sm" loading={checking} leadingIcon={<RefreshCw className="size-4" aria-hidden="true" />} onClick={onCheck}>
          {t('xpanelEmail.mailProtection.checkNow')}
        </Button>
      </div>
      <ul className="divide-y divide-line">
        {lines.map(line => (
          <li key={line.id} className="space-y-1 py-3">
            <div className="flex flex-wrap items-center gap-3">
              {line.ltr ? <LtrCode className="wrap-anywhere">{line.name}</LtrCode> : <span className="font-medium">{line.name}</span>}
              <StatusBadge tone={line.ok ? 'ok' : 'warn'} label={t(line.ok ? 'xpanelEmail.deliverability.passed' : 'xpanelEmail.mailProtection.needsAttention')} />
            </div>
            <p className="text-[13px] leading-(--ds-lh-13) text-text-2">{line.words}</p>
          </li>
        ))}
      </ul>
    </div>
  )
}
