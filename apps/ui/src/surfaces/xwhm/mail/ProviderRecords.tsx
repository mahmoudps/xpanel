import { Pencil, Plus, Trash2 } from 'lucide-react'
import { useState } from 'react'
import { ActionMenu, Bdi, Button, ConfirmDialog, DataTable, Drawer, ErrorState, Select, Skeleton, StatusBadge, useToast } from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { RecordInput, type RecordField, type RecordValues } from '../server/RecordList.tsx'
import { bi, extractErrorInfo } from '../server/shared.tsx'

interface ProviderRecord {
  readonly recordId: string
  readonly type: string
  readonly host: string
  readonly content: string
  readonly ttl: number
  readonly proxied: boolean
  readonly priority: number | null
  readonly comment: string
}

interface RecordsAnswer {
  readonly domain: string | null
  readonly records: readonly ProviderRecord[]
  readonly truncated: boolean
}

const BASE = '/api/server/sec/dns-providers/records'
const TYPES = ['A', 'AAAA', 'CNAME', 'TXT', 'MX']

/** The records of a linked domain as Cloudflare holds them, changed there directly. */
export function ProviderRecords({ domains }: { readonly domains: readonly string[] }) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const [chosen, setChosen] = useState('')
  const domain = domains.includes(chosen) ? chosen : domains[0] ?? ''
  const { data, error, reload } = useLiveResource(
    (signal) => domain
      ? apiGet<RecordsAnswer>(`${BASE}?domain=${encodeURIComponent(domain)}`, { signal })
      : Promise.resolve<RecordsAnswer>({ domain: null, records: [], truncated: false }),
    { deps: [domain, locale] },
  )
  const [form, setForm] = useState<{ record: ProviderRecord | null; values: RecordValues } | null>(null)
  const [saving, setSaving] = useState(false)
  const [refused, setRefused] = useState<string | null>(null)
  const [removing, setRemoving] = useState<ProviderRecord | null>(null)

  const canProxy = (values: RecordValues) => ['A', 'AAAA', 'CNAME'].includes(String(values.type))
  const fields: readonly RecordField[] = [
    { id: 'type', kind: 'select', initial: 'A', label: bi(locale, 'Type', 'النوع'), options: TYPES.map(type => ({ value: type, label: type, technical: true })) },
    { id: 'host', kind: 'technical', initial: domain, required: true, label: bi(locale, 'Full name', 'الاسم الكامل'), hint: bi(locale, `The domain itself or a name that ends in .${domain}`, `النطاق نفسه أو اسم ينتهي بـ ‎.${domain}`) },
    { id: 'content', kind: 'technical', initial: '', required: true, label: bi(locale, 'Value', 'القيمة') },
    { id: 'priority', kind: 'number', initial: 10, min: 0, max: 65535, label: bi(locale, 'Priority', 'الأولوية'), when: (values) => values.type === 'MX' },
    { id: 'proxied', kind: 'switch', initial: false, label: bi(locale, 'Proxy through Cloudflare', 'التمرير عبر Cloudflare'), when: canProxy },
    { id: 'ttl', kind: 'number', initial: 1, min: 1, max: 86400, label: bi(locale, 'TTL (s)', 'مدة الصلاحية TTL (ث)'), hint: bi(locale, '1 is automatic; otherwise 60 to 86400.', 'القيمة 1 تلقائية، وإلا فمن 60 إلى 86400.'), when: (values) => !(canProxy(values) && values.proxied === true) },
    { id: 'comment', kind: 'text', initial: '', label: bi(locale, 'Remark', 'ملاحظة') },
  ]
  const shown = form ? fields.filter(field => field.when?.(form.values) ?? true) : []
  const name = (record: ProviderRecord) => `${record.host} ${record.type}`

  const open = (record: ProviderRecord | null) => {
    setRefused(null)
    const held = (record ?? {}) as Readonly<Record<string, unknown>>
    setForm({ record, values: Object.fromEntries(fields.map(field => [field.id, (held[field.id] ?? field.initial) as RecordValues[string]])) })
  }

  const save = async () => {
    if (!form) return
    setSaving(true)
    setRefused(null)
    try {
      const { values, record } = form
      await apiPost(`${BASE}/${record ? 'update' : 'create'}`, {
        ...values,
        domain,
        recordId: record?.recordId,
        ttl: Number(values.ttl),
        priority: values.type === 'MX' ? Number(values.priority) : undefined,
        proxied: canProxy(values) && values.proxied === true,
      })
      setForm(null)
      pushToast({ tone: 'ok', title: bi(locale, 'Saved at Cloudflare', 'حُفظ لدى Cloudflare') })
      await reload()
    } catch (err) {
      setRefused(extractErrorInfo(err, locale).message)
    } finally {
      setSaving(false)
    }
  }

  if (error) return <ErrorState message={extractErrorInfo(error, locale).message} onRetry={() => void reload()} />
  if (!data) return <Skeleton heightClass="h-60" />
  return (
    <>
      <DataTable
        rows={data.records}
        getRowId={(row) => row.recordId}
        getRowLabel={name}
        searchable
        toolbarExtra={domain && (
          <div className="flex flex-wrap items-center gap-2">
            <Select
              ariaLabel={bi(locale, 'Linked domain', 'النطاق المرتبط')}
              value={domain}
              onValueChange={setChosen}
              options={domains.map(value => ({ value, label: value, technical: true }))}
            />
            {data.truncated && <StatusBadge tone="warn" label={bi(locale, 'Only the first 500 records', 'أول 500 سجل فقط')} />}
            <Button variant="primary" leadingIcon={<Plus className="size-4" />} onClick={() => open(null)}>{bi(locale, 'Add record', 'إضافة سجل')}</Button>
          </div>
        )}
        emptyTitle={domain ? bi(locale, 'No records', 'لا توجد سجلات') : bi(locale, 'No linked domains', 'لا توجد نطاقات مرتبطة')}
        emptyDescription={domain ? undefined : bi(locale, 'Link a domain to a provider account first.', 'اربط نطاقًا بحساب مزوّد أولًا.')}
        columns={[
          { id: 'host', header: bi(locale, 'Name', 'الاسم'), mobileRole: 'primary', sortValue: (row) => row.host, cell: (row) => <Bdi className="font-mono text-text">{row.host}</Bdi> },
          { id: 'type', header: bi(locale, 'Type', 'النوع'), mobileRole: 'metric', sortValue: (row) => row.type, cell: (row) => <StatusBadge tone="neutral" label={row.type} /> },
          { id: 'content', header: bi(locale, 'Value', 'القيمة'), mobileRole: 'secondary', cell: (row) => <Bdi className="font-mono text-[13px] wrap-anywhere">{row.priority === null ? row.content : `${row.priority} ${row.content}`}</Bdi> },
          { id: 'ttl', header: 'TTL', numeric: true, cell: (row) => row.ttl === 1 ? bi(locale, 'Automatic', 'تلقائي') : <Bdi>{row.ttl}</Bdi> },
          { id: 'proxied', header: bi(locale, 'Proxy', 'الوكيل'), cell: (row) => row.proxied ? t('common.enabled') : t('common.disabled') },
          {
            id: 'actions', header: t('common.actions'), align: 'end', mobileRole: 'actions',
            cell: (row) => (
              <ActionMenu
                label={`${t('common.actions')}: ${name(row)}`}
                items={[
                  { id: 'edit', label: t('common.edit'), icon: <Pencil className="size-4" />, onSelect: () => open(row) },
                  { id: 'delete', label: t('common.delete'), icon: <Trash2 className="size-4" />, destructive: true, onSelect: () => setRemoving(row) },
                ]}
              />
            ),
          },
        ]}
      />

      <Drawer
        open={form !== null}
        onOpenChange={(next) => { if (!next) setForm(null) }}
        title={form?.record ? name(form.record) : bi(locale, 'Add record', 'إضافة سجل')}
        footer={
          <div className="flex items-center justify-end gap-2">
            <Button variant="ghost" onClick={() => setForm(null)}>{t('common.cancel')}</Button>
            <Button variant="primary" loading={saving} disabled={!String(form?.values.content ?? '').trim()} onClick={() => void save()}>{t('common.save')}</Button>
          </div>
        }
      >
        {form && (
          <div className="ds-form">
            {refused && <ErrorState message={refused} />}
            {shown.map(field => (
              <RecordInput
                key={field.id}
                field={field}
                value={form.values[field.id] ?? field.initial}
                onChange={(value) => setForm(current => current && { ...current, values: { ...current.values, [field.id]: value } })}
              />
            ))}
          </div>
        )}
      </Drawer>

      <ConfirmDialog
        open={removing !== null}
        onOpenChange={(next) => { if (!next) setRemoving(null) }}
        title={bi(locale, 'Delete this record at Cloudflare?', 'حذف هذا السجل لدى Cloudflare؟')}
        description={bi(locale, 'Whatever depends on this record stops being found as soon as Cloudflare applies the change. This cannot be undone.', 'يتعذر الوصول إلى ما يعتمد على هذا السجل فور تطبيق Cloudflare للتغيير. لا يمكن التراجع.')}
        targetLabel={removing ? name(removing) : ''}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={async () => {
          if (!removing) return
          await apiPost(`${BASE}/remove`, { domain, recordId: removing.recordId })
          await reload()
        }}
      />
    </>
  )
}
