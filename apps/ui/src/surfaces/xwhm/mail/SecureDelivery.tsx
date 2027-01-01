import { useState } from 'react'
import { Bdi, DateCell } from '../../../components/Bdi.tsx'
import {
  Button, Card, CardBody, CardHeader, DataTable, ErrorState, Field, Form, Input, StatusBadge, Switch, TableSkeleton, useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import './messages.ts'
import { describeMailxApplication, extractErrorMessage, formatTimestamp, type MailxSectionResponse } from './shared.tsx'

interface HeldPolicy {
  readonly domain: string
  readonly mode: 'enforce' | 'testing' | 'none'
  readonly mx: readonly string[]
  readonly fetchedAt: string | null
  readonly endsAt: string | null
  readonly valid: boolean
}

interface HeldPolicies {
  readonly listening: boolean
  readonly total: number
  readonly policies: readonly HeldPolicy[]
}

interface Checked {
  readonly domain: string
  readonly enforced: boolean
  readonly policy: HeldPolicy | null
}

/** Mail that leaves: whether the rules other domains publish for a protected delivery are kept (MTA-STS). */
export function SecureDelivery() {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const say = (key: string) => t(`xwhmMail.secureDelivery.${key}`)
  const { data, loading, error, reload } = useLiveResource(async (signal) => {
    const [section, held] = await Promise.all([
      apiGet<MailxSectionResponse<{ mtaSts: boolean }>>('/api/server/mailx/delivery', { signal }),
      apiGet<HeldPolicies>('/api/server/mail-tls-policies', { signal }),
    ])
    return { section, held }
  }, { topics: ['state', 'job'] })
  const [saving, setSaving] = useState(false)
  const [domain, setDomain] = useState('')
  const [asking, setAsking] = useState(false)
  const [checked, setChecked] = useState<Checked | null>(null)
  const [problem, setProblem] = useState<string | null>(null)

  if (loading) return <TableSkeleton rows={3} columns={4} />
  if (error || !data) return <ErrorState message={extractErrorMessage(error, locale).message} onRetry={reload} />

  const on = data.section.policy.mtaSts
  const save = async (mtaSts: boolean) => {
    setSaving(true)
    try {
      const saved = await apiPut<MailxSectionResponse<{ mtaSts: boolean }>>('/api/server/mailx/delivery', {
        expectedRevision: data.section.revision, policy: { mtaSts },
      })
      pushToast(describeMailxApplication(saved.application, locale))
      await reload()
    } catch (err) {
      pushToast({ tone: 'bad', title: say('notSaved'), description: extractErrorMessage(err, locale).message })
    } finally {
      setSaving(false)
    }
  }
  const ask = async () => {
    setAsking(true)
    setProblem(null)
    setChecked(null)
    try {
      setChecked(await apiPost<Checked>('/api/server/mail-tls-policies/check', { domain: domain.trim() }))
      await reload()
    } catch (err) {
      setProblem(extractErrorMessage(err, locale).message)
    } finally {
      setAsking(false)
    }
  }
  const columns: DataTableColumn<HeldPolicy>[] = [
    { id: 'domain', header: say('domain'), mobileRole: 'primary', sortValue: row => row.domain, cell: row => <Bdi className="font-mono wrap-anywhere">{row.domain}</Bdi> },
    { id: 'mode', header: say('rule'), sortValue: row => row.mode, cell: row => <StatusBadge tone={row.mode === 'enforce' ? 'ok' : 'neutral'} label={say(`mode.${row.mode}`)} /> },
    { id: 'mx', header: say('servers'), cell: row => <Bdi className="font-mono text-[13px] leading-(--ds-lh-13) wrap-anywhere">{row.mx.join(', ')}</Bdi> },
    { id: 'ends', header: say('ends'), sortValue: row => row.endsAt ?? '', cell: row => <DateCell>{formatTimestamp(row.endsAt, locale)}</DateCell> },
  ]
  return (
    <div className="space-y-6">
      <Card>
        <CardHeader title={say('title')} subtitle={say('note')} />
        <CardBody>
          <div className="space-y-6">
            <Switch checked={on} disabled={saving} onCheckedChange={value => void save(value)} label={say('keep')} description={say('keepNote')} />
            {on && !data.held.listening && <p role="alert" className="text-warn">{say('notListening')}</p>}
            <Form className="ds-form max-w-2xl" onSubmit={() => void ask()}>
              <Field label={say('ask')} required name="domain" hint={say('askNote')}>
                {({ id, describedBy }) => (
                  <div className="flex flex-wrap gap-3">
                    <div className="min-w-0 grow basis-56">
                      <Input id={id} aria-describedby={describedBy} technicalLtr placeholder="example.com" value={domain} disabled={asking}
                        onChange={event => setDomain(event.target.value)} />
                    </div>
                    <Button type="submit" loading={asking}>{t('xwhmMail.secureDelivery.askNow')}</Button>
                  </div>
                )}
              </Field>
              {problem && <p role="alert" className="text-bad wrap-anywhere">{problem}</p>}
              {checked && (
                <p role="status">
                  <Bdi className="font-mono">{checked.domain}</Bdi>{': '}
                  {say(checked.enforced ? 'found.enforce' : checked.policy ? 'found.testing' : 'found.none')}
                </p>
              )}
            </Form>
          </div>
        </CardBody>
      </Card>
      <DataTable
        rows={data.held.policies}
        columns={columns}
        getRowId={row => row.domain}
        searchable={data.held.policies.length > 10}
        searchMatcher={(row, query) => row.domain.includes(query)}
        scrollRegionLabel={say('held')}
        emptyTitle={say('noneTitle')}
        emptyDescription={say(on ? 'noneNote' : 'offNote')}
      />
    </div>
  )
}
