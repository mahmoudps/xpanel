import { Pencil, Plus, RefreshCw, Trash2 } from 'lucide-react'
import { useState, type FormEvent } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  ConfirmDialog,
  DataTable,
  Dialog,
  ErrorState,
  Field,
  Input,
  LiveFormNotice,
  Select,
  StatusBadge,
  TableSkeleton,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { formatDateTime } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import { bi, extractErrorInfo } from './shared.tsx'

const ROUTE = '/api/server/host-tools/ddns'
const SETTINGS_ROUTE = '/api/server/host-tools/ddns-settings'
type Provider = 'local' | 'cloudflare' | 'dyndns2'

interface DdnsRecord {
  readonly id: string
  readonly hostname: string
  readonly provider: Provider
  readonly server: string
  readonly username: string
  readonly secretSet: boolean
}

interface DdnsView {
  readonly rows: readonly DdnsRecord[]
  readonly status: {
    readonly checkedAt: string | null
    readonly ip: string | null
    readonly records: Record<string, { readonly ip?: string; readonly error?: string; readonly at: string }>
  }
  readonly revision: string
}

interface DdnsSettings {
  readonly intervalMinutes: number
  readonly ipSource: string
}

const NEW_RECORD = { id: '', hostname: '', provider: 'local' as Provider, server: '', username: '', secretSet: false }

function checkError(locale: LocaleCode, code: string): string {
  switch (code) {
    case 'ddns_provider_refused': return bi(locale, 'Refused by the provider', 'رفضه المزوّد')
    case 'ddns_provider_unreachable': return bi(locale, 'The provider does not answer', 'المزوّد لا يجيب')
    case 'ddns_record_ambiguous': return bi(locale, 'More than one record has this name', 'أكثر من سجل يحمل هذا الاسم')
    case 'ddns_zone_unknown': return bi(locale, 'No zone holds this name', 'لا توجد منطقة تضم هذا الاسم')
    case 'ddns_zone_write_failed':
    case 'ddns_reconcile_failed': return bi(locale, 'The zone was not updated', 'لم تُحدَّث المنطقة')
    default: return bi(locale, 'Check failed', 'فشل الفحص')
  }
}

/** Keeps host names on this server's public address when that address changes. */
export function DynamicDnsSection() {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const { data, error, reload } = useLiveResource(async (signal) => {
    const [view, settings] = await Promise.all([
      apiGet<DdnsView>(ROUTE, { signal }),
      apiGet<DdnsSettings>(SETTINGS_ROUTE, { signal }),
    ])
    return { view, settings }
  })
  const form = useLiveForm(
    data && { interval: String(data.settings.intervalMinutes), source: data.settings.ipSource },
    { interval: '10', source: 'https://api.ipify.org' },
  )
  const [editing, setEditing] = useState<DdnsRecord | null>(null)
  const [secret, setSecret] = useState('')
  const [problem, setProblem] = useState<string | null>(null)
  const [removing, setRemoving] = useState<DdnsRecord | null>(null)
  const [busy, setBusy] = useState<'record' | 'settings' | 'check' | null>(null)

  if (!data) return error ? <ErrorState message={extractErrorInfo(error, locale).message} onRetry={() => void reload()} /> : <TableSkeleton rows={3} columns={4} />

  const { rows, status, revision } = data.view
  const providers: Record<Provider, string> = {
    local: bi(locale, 'This server’s DNS', 'DNS هذا الخادم'),
    cloudflare: 'Cloudflare',
    dyndns2: 'DynDNS 2',
  }
  const close = () => {
    setEditing(null)
    setSecret('')
    setProblem(null)
  }
  const run = async (kind: 'settings' | 'check', task: () => Promise<unknown>, done: string) => {
    if (busy) return
    setBusy(kind)
    try {
      await task()
      await reload()
      pushToast({ tone: 'ok', title: done })
    } catch (err) {
      pushToast({ tone: 'bad', title: extractErrorInfo(err, locale).message })
    } finally {
      setBusy(null)
    }
  }
  const saveRecord = async (event: FormEvent) => {
    event.preventDefault()
    if (!editing || busy) return
    setBusy('record')
    setProblem(null)
    const { id, hostname, provider, server, username } = editing
    const body = {
      hostname: hostname.trim(),
      provider,
      server: provider === 'dyndns2' ? server.trim() : '',
      username: provider === 'dyndns2' ? username.trim() : '',
      secret: provider === 'local' ? '' : secret,
      expectedRevision: revision,
    }
    try {
      if (id) await apiPut(`${ROUTE}/${encodeURIComponent(id)}`, body)
      else await apiPost(ROUTE, body)
      close()
      await reload()
      pushToast({ tone: 'ok', title: bi(locale, 'Record saved', 'حُفظ السجل') })
    } catch (err) {
      setProblem(extractErrorInfo(err, locale).message)
    } finally {
      setBusy(null)
    }
  }

  const columns: readonly DataTableColumn<DdnsRecord>[] = [
    {
      id: 'hostname',
      header: bi(locale, 'Host name', 'اسم المضيف'),
      mobileRole: 'primary',
      sortValue: row => row.hostname,
      cell: row => (
        <div className="min-w-0">
          <Bdi className="block truncate font-mono font-medium text-text">{row.hostname}</Bdi>
          <span className="text-[13px] text-muted">{providers[row.provider]}</span>
        </div>
      ),
    },
    {
      id: 'status',
      header: t('common.status'),
      mobileRole: 'metric',
      cell: (row) => {
        const last = status.records[row.id]
        if (!last) return <StatusBadge tone="neutral" label={bi(locale, 'Not checked yet', 'لم يُفحص بعد')} />
        return last.error
          ? <StatusBadge tone="bad" label={checkError(locale, last.error)} />
          : <StatusBadge tone="ok" label={last.ip ?? ''} />
      },
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <div className="flex justify-end gap-2">
          <Button size="sm" variant="secondary" iconOnly aria-label={`${t('common.edit')} ${row.hostname}`} onClick={() => setEditing(row)}><Pencil className="size-4" aria-hidden="true" /></Button>
          <Button size="sm" variant="danger" iconOnly aria-label={`${t('common.delete')} ${row.hostname}`} onClick={() => setRemoving(row)}><Trash2 className="size-4" aria-hidden="true" /></Button>
        </div>
      ),
    },
  ]

  return (
    <div className="space-y-6">
      <DataTable
        rows={rows}
        columns={columns}
        getRowId={row => row.id}
        getRowLabel={row => row.hostname}
        toolbarExtra={
          <div className="flex flex-wrap gap-2">
            <Button variant="secondary" loading={busy === 'check'} disabled={rows.length === 0} leadingIcon={<RefreshCw className="size-4" />} onClick={() => void run('check', () => apiPost(`${ROUTE}/check`, {}), bi(locale, 'Address checked', 'فُحص العنوان'))}>{bi(locale, 'Check now', 'فحص الآن')}</Button>
            <Button variant="primary" leadingIcon={<Plus className="size-4" />} onClick={() => setEditing(NEW_RECORD)}>{bi(locale, 'Add host name', 'إضافة اسم مضيف')}</Button>
          </div>
        }
        emptyTitle={bi(locale, 'No dynamic host names', 'لا توجد أسماء مضيفة ديناميكية')}
        emptyDescription={bi(locale, 'Add a name that follows a changing address.', 'أضف اسمًا يتبع عنوانًا متغيرًا.')}
      />
      <form onSubmit={(event) => {
        event.preventDefault()
        void run('settings', async () => {
          await apiPut(SETTINGS_ROUTE, { intervalMinutes: Number(form.values.interval), ipSource: form.values.source.trim(), expectedRevision: revision })
          form.markSaved()
        }, bi(locale, 'Settings saved', 'حُفظت الإعدادات'))
      }}
      >
        <Card>
          <CardHeader
            title={bi(locale, 'Address check', 'فحص العنوان')}
            subtitle={status.checkedAt && status.ip
              ? <>{bi(locale, 'Last address', 'آخر عنوان')} <Bdi>{status.ip}</Bdi> · <Bdi>{formatDateTime(status.checkedAt, locale)}</Bdi></>
              : undefined}
          />
          <CardBody className="grid grid-cols-1 gap-4 sm:grid-cols-2">
            <LiveFormNotice form={form} className="sm:col-span-2" />
            <Field label={bi(locale, 'Check every (5-1440 minutes)', 'الفحص كل (5-1440 دقيقة)')}>
              {({ id }) => <Input id={id} type="number" technicalLtr min={5} max={1440} value={form.values.interval} onChange={event => form.set('interval', event.target.value)} />}
            </Field>
            <Field label={bi(locale, 'Address source (HTTPS)', 'مصدر العنوان (HTTPS)')}>
              {({ id }) => <Input id={id} type="url" technicalLtr value={form.values.source} onChange={event => form.set('source', event.target.value)} />}
            </Field>
          </CardBody>
          <CardFooter><Button type="submit" variant="primary" loading={busy === 'settings'}>{t('common.save')}</Button></CardFooter>
        </Card>
      </form>
      <Dialog
        open={editing !== null}
        onOpenChange={(open) => { if (!open) close() }}
        busy={busy === 'record'}
        title={editing?.id ? bi(locale, 'Edit host name', 'تعديل اسم المضيف') : bi(locale, 'Add host name', 'إضافة اسم مضيف')}
        footer={
          <>
            <Button variant="secondary" disabled={busy === 'record'} onClick={close}>{t('common.cancel')}</Button>
            <Button type="submit" form="ddns-record-form" variant="primary" loading={busy === 'record'}>{t('common.save')}</Button>
          </>
        }
      >
        {editing && (
          <form id="ddns-record-form" className="ds-form" noValidate onSubmit={event => void saveRecord(event)}>
            {problem && <ErrorState message={problem} />}
            <Field label={bi(locale, 'Host name', 'اسم المضيف')} required>
              {({ id }) => <Input id={id} technicalLtr maxLength={253} value={editing.hostname} onChange={event => setEditing({ ...editing, hostname: event.target.value })} />}
            </Field>
            <Field label={bi(locale, 'DNS provider', 'مزوّد DNS')}>
              {({ id }) => <Select id={id} value={editing.provider} onValueChange={value => setEditing({ ...editing, provider: value as Provider })} options={(Object.keys(providers) as Provider[]).map(value => ({ value, label: providers[value] }))} />}
            </Field>
            {editing.provider === 'dyndns2' && (
              <>
                <Field label={bi(locale, 'Update URL (HTTPS)', 'رابط التحديث (HTTPS)')} required>
                  {({ id }) => <Input id={id} type="url" technicalLtr value={editing.server} onChange={event => setEditing({ ...editing, server: event.target.value })} />}
                </Field>
                <Field label={t('auth.usernameLabel')} required>
                  {({ id }) => <Input id={id} technicalLtr autoComplete="off" maxLength={128} value={editing.username} onChange={event => setEditing({ ...editing, username: event.target.value })} />}
                </Field>
              </>
            )}
            {editing.provider !== 'local' && (
              <Field
                label={editing.provider === 'cloudflare' ? bi(locale, 'API token', 'رمز API') : bi(locale, 'Password', 'كلمة المرور')}
                hint={editing.secretSet ? bi(locale, 'Leave empty to keep the saved one.', 'اتركه فارغًا للإبقاء على المحفوظ.') : undefined}
                required={!editing.secretSet}
              >
                {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} type="password" technicalLtr autoComplete="new-password" maxLength={256} value={secret} onChange={event => setSecret(event.target.value)} />}
              </Field>
            )}
          </form>
        )}
      </Dialog>
      <ConfirmDialog
        reversible={false}
        open={removing !== null}
        onOpenChange={(open) => { if (!open) setRemoving(null) }}
        title={bi(locale, 'Stop updating this host name', 'إيقاف تحديث اسم المضيف')}
        description={bi(locale, 'The address of this host name is no longer updated. Its current DNS record stays as it is. This cannot be undone, but you can add the name again.', 'لن يُحدَّث عنوان اسم المضيف هذا، ويبقى سجل DNS الحالي كما هو. لا يمكن التراجع، لكن يمكنك إضافة الاسم من جديد.')}
        targetLabel={removing?.hostname ?? ''}
        destructive
        onConfirm={async () => {
          if (!removing) return
          await apiDelete(`${ROUTE}/${encodeURIComponent(removing.id)}`, { expectedRevision: revision })
          await reload()
        }}
      />
    </div>
  )
}
