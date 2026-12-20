import { Copy, Plus, Trash2 } from 'lucide-react'
import { useEffect, useMemo, useState, type FormEvent, type ReactNode } from 'react'
import { Bdi } from '../components/Bdi.tsx'
import { Button } from '../components/Button.tsx'
import { ConfirmDialog } from '../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../components/DataTable.tsx'
import { Dialog } from '../components/Dialog.tsx'
import { Field } from '../components/Field.tsx'
import { Input } from '../components/Input.tsx'
import { Select } from '../components/Select.tsx'
import { StatusBadge } from '../components/StatusBadge.tsx'
import { Tabs } from '../components/Tabs.tsx'
import { useToast } from '../components/Toast.tsx'
import { apiDelete, apiGet, apiPost } from '../lib/api-client.ts'
import { formatDateTime, formatNumber, toAsciiDigits } from '../lib/formatters.ts'
import { useI18n } from '../lib/i18n.tsx'
import { useLiveResource } from '../lib/live-resource.ts'
import { formatApiError, FormattedTime, TechnicalCode, tr } from './xpanel/ops/shared.tsx'

interface SslKeyItem {
  readonly id: string
  readonly label: string | null
  readonly modifiedAt: string
  readonly valid: boolean
  readonly publicKeySha256: string | null
  readonly keyType: 'rsa' | 'ec' | null
  readonly bits: number | null
  readonly curve: string | null
}

interface SslCsrItem {
  readonly id: string
  readonly label: string | null
  readonly modifiedAt: string
  readonly valid: boolean
  readonly publicKeySha256: string | null
  readonly commonName: string | null
  readonly names: readonly string[]
}

export interface SslCertificateItem {
  readonly id: string
  readonly label: string | null
  readonly modifiedAt: string
  readonly valid: boolean
  readonly publicKeySha256: string | null
  readonly commonName: string | null
  readonly names: readonly string[]
  readonly issuer: string | null
  readonly selfSigned: boolean | null
  readonly notBefore: string | null
  readonly notAfter: string | null
  readonly fingerprintSha256: string | null
}

export interface SslStoreView {
  readonly directory: 'absent' | 'ready' | 'unmanageable'
  readonly keys: readonly SslKeyItem[]
  readonly csrs: readonly SslCsrItem[]
  readonly certificates: readonly SslCertificateItem[]
  readonly keyTypes?: readonly string[]
  readonly defaultKeyType?: string | null
}

export function certExpiryTone(notAfter: string): 'ok' | 'warn' | 'bad' {
  const ms = Date.parse(notAfter) - Date.now()
  if (!Number.isFinite(ms) || ms <= 0) return 'bad'
  if (ms <= 30 * 86_400_000) return 'warn'
  return 'ok'
}

/**
 * The keys, signing requests and certificates kept under `base` (an account's store or the
 * server's), with the dialogs that create, show and remove them.
 */
export function useSslStore(base: string | null, certificateAction?: (certificate: SslCertificateItem) => ReactNode) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()

  const { data, loading, error: loadError, reload: load } = useLiveResource(
    async (signal) => (base ? apiGet<SslStoreView>(base, { signal }) : null),
    { deps: [base] },
  )
  const error = loadError ? formatApiError(loadError, t('states.errorDefaultBody')) : null
  const [tab, setTab] = useState<'keys' | 'csrs' | 'certificates'>('keys')

  const [createOpen, setCreateOpen] = useState(false)
  const [keyType, setKeyType] = useState('rsa-2048')
  const [labelInput, setLabelInput] = useState('')
  const [namesInput, setNamesInput] = useState('')
  const [submitting, setSubmitting] = useState(false)

  const [pemView, setPemView] = useState<{ readonly id: string; readonly pem: string } | null>(null)
  const [deleteTarget, setDeleteTarget] = useState<{ readonly segment: 'keys' | 'csrs' | 'certificates'; readonly id: string; readonly modifiedAt: string } | null>(null)

  const defaultKeyType = data?.defaultKeyType
  useEffect(() => {
    if (defaultKeyType) setKeyType(defaultKeyType)
  }, [defaultKeyType])

  const viewPem = async (segment: 'keys' | 'csrs' | 'certificates', id: string) => {
    if (!base) return
    try {
      const res = await apiGet<{ pem: string }>(`${base}/${segment}/${id}`)
      setPemView({ id, pem: res.pem })
    } catch (err) {
      pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
    }
  }

  const keyCols = useMemo<DataTableColumn<SslKeyItem>[]>(() => [
    {
      id: 'id',
      header: tr(locale, 'Key ID / Label', 'معرّف المفتاح / التسمية'),
      cell: r => (
        <div>
          <div className="font-medium text-text">{r.label ?? r.id}</div>
          <div className="text-[12px] text-muted"><TechnicalCode>{r.id}</TechnicalCode></div>
        </div>
      ),
      sortValue: r => r.label ?? r.id,
      mobileRole: 'primary',
    },
    {
      id: 'type',
      header: tr(locale, 'Algorithm', 'الخوارزمية'),
      cell: r => (
        <Bdi>{toAsciiDigits(`${r.keyType?.toUpperCase() ?? '—'} ${r.bits ? `${r.bits}b` : r.curve ?? ''}`.trim())}</Bdi>
      ),
      mobileRole: 'metric',
    },
    {
      id: 'modified',
      header: tr(locale, 'Modified', 'التعديل'),
      cell: r => <FormattedTime value={r.modifiedAt} locale={locale} />,
      sortValue: r => r.modifiedAt,
      mobileRole: 'secondary',
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <div className="inline-flex gap-2">
          <Button variant="secondary" size="sm" onClick={() => { void viewPem('keys', r.id) }}>
            {tr(locale, 'View PEM', 'عرض PEM')}
          </Button>
          <Button
            variant="danger"
            size="sm"
            iconOnly
            aria-label={t('common.delete')}
            onClick={() => setDeleteTarget({ segment: 'keys', id: r.id, modifiedAt: r.modifiedAt })}
          >
            <Trash2 className="size-3.5" aria-hidden="true" />
          </Button>
        </div>
      ),
    },
  ], [locale, t])

  const csrCols = useMemo<DataTableColumn<SslCsrItem>[]>(() => [
    {
      id: 'cn',
      header: tr(locale, 'Common name / Domains', 'الاسم الشائع / النطاقات'),
      cell: r => (
        <div>
          <div className="font-medium text-text"><Bdi>{r.label ?? r.commonName ?? r.id}</Bdi></div>
          <div className="text-[12px] text-muted"><TechnicalCode>{r.names.join(', ')}</TechnicalCode></div>
        </div>
      ),
      sortValue: r => r.commonName ?? r.id,
      mobileRole: 'primary',
    },
    {
      id: 'modified',
      header: tr(locale, 'Modified', 'التعديل'),
      cell: r => <FormattedTime value={r.modifiedAt} locale={locale} />,
      sortValue: r => r.modifiedAt,
      mobileRole: 'secondary',
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <div className="inline-flex gap-2">
          <Button variant="secondary" size="sm" onClick={() => { void viewPem('csrs', r.id) }}>
            {tr(locale, 'View PEM', 'عرض PEM')}
          </Button>
          <Button
            variant="danger"
            size="sm"
            iconOnly
            aria-label={t('common.delete')}
            onClick={() => setDeleteTarget({ segment: 'csrs', id: r.id, modifiedAt: r.modifiedAt })}
          >
            <Trash2 className="size-3.5" aria-hidden="true" />
          </Button>
        </div>
      ),
    },
  ], [locale, t])

  const certCols = useMemo<DataTableColumn<SslCertificateItem>[]>(() => [
    {
      id: 'cn',
      header: tr(locale, 'Certificate', 'الشهادة'),
      cell: r => (
        <div>
          <div className="font-medium text-text"><Bdi>{r.label ?? r.commonName ?? r.id}</Bdi></div>
          <div className="text-[12px] text-muted"><TechnicalCode>{r.names.join(', ')}</TechnicalCode></div>
        </div>
      ),
      sortValue: r => r.commonName ?? r.id,
      mobileRole: 'primary',
    },
    {
      id: 'issuer',
      header: tr(locale, 'Issuer', 'الجهة المُصدرة'),
      cell: r => <Bdi>{r.issuer ?? '—'}</Bdi>,
      mobileRole: 'secondary',
    },
    {
      id: 'expires',
      header: tr(locale, 'Expires', 'تنتهي'),
      cell: r => r.notAfter ? <StatusBadge tone={certExpiryTone(r.notAfter)} label={formatDateTime(r.notAfter, locale)} /> : <span>—</span>,
      mobileRole: 'metric',
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <div className="inline-flex gap-2">
          {certificateAction?.(r)}
          <Button variant="secondary" size="sm" onClick={() => { void viewPem('certificates', r.id) }}>
            {tr(locale, 'View PEM', 'عرض PEM')}
          </Button>
          <Button
            variant="danger"
            size="sm"
            iconOnly
            aria-label={t('common.delete')}
            onClick={() => setDeleteTarget({ segment: 'certificates', id: r.id, modifiedAt: r.modifiedAt })}
          >
            <Trash2 className="size-3.5" aria-hidden="true" />
          </Button>
        </div>
      ),
    },
  ], [locale, t, certificateAction])

  const createAction = {
    label: tab === 'keys'
      ? tr(locale, 'Generate key', 'إنشاء مفتاح')
      : tab === 'csrs'
        ? tr(locale, 'Generate CSR', 'إنشاء CSR')
        : tr(locale, 'Generate self-signed', 'إنشاء شهادة ذاتية'),
    icon: <Plus className="size-4" />,
    onClick: () => setCreateOpen(true),
  }

  const view = (
    <>
      {data && (
        <Tabs
          value={tab}
          onValueChange={(v) => setTab(v as typeof tab)}
          items={[
            {
              value: 'keys',
              label: `${tr(locale, 'Private keys', 'المفاتيح الخاصة')} (${formatNumber(data.keys.length, locale)})`,
              content: <DataTable rows={data.keys} columns={keyCols} getRowId={r => r.id} getRowLabel={r => r.label ?? r.id} />,
            },
            {
              value: 'csrs',
              label: `${tr(locale, 'CSRs', 'طلبات التوقيع')} (${formatNumber(data.csrs.length, locale)})`,
              content: <DataTable rows={data.csrs} columns={csrCols} getRowId={r => r.id} getRowLabel={r => r.commonName ?? r.id} />,
            },
            {
              value: 'certificates',
              label: `${tr(locale, 'Certificates', 'الشهادات')} (${formatNumber(data.certificates.length, locale)})`,
              content: <DataTable rows={data.certificates} columns={certCols} getRowId={r => r.id} getRowLabel={r => r.commonName ?? r.id} />,
            },
          ]}
        />
      )}

      <Dialog
        open={createOpen}
        onOpenChange={setCreateOpen}
        title={tab === 'keys'
          ? tr(locale, 'Generate private key', 'إنشاء مفتاح خاص')
          : tab === 'csrs'
            ? tr(locale, 'Generate CSR', 'إنشاء طلب توقيع شهادة')
            : tr(locale, 'Generate self-signed certificate', 'إنشاء شهادة موقعة ذاتيًا')}
      >
        <form
          className="ds-form"
          onSubmit={async (e: FormEvent) => {
            e.preventDefault()
            if (!base || submitting) return
            setSubmitting(true)
            try {
              const names = namesInput.split(/[,\s]+/).map(s => s.trim()).filter(Boolean)
              const body = tab === 'keys'
                ? { keyType, ...(labelInput.trim() ? { label: labelInput.trim() } : {}) }
                : tab === 'csrs'
                  ? { keyType, names, ...(labelInput.trim() ? { label: labelInput.trim() } : {}) }
                  : { keyType, names, days: 365, ...(labelInput.trim() ? { label: labelInput.trim() } : {}) }
              await apiPost(`${base}/${tab}`, body)
              pushToast({ title: tr(locale, 'Created in SSL storage', 'تم الإنشاء في مخزن SSL'), tone: 'ok' })
              setCreateOpen(false)
              setLabelInput('')
              setNamesInput('')
              await load()
            } catch (err) {
              pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
            } finally {
              setSubmitting(false)
            }
          }}
        >
          <Field label={tr(locale, 'Key type', 'نوع المفتاح')} required>
            {({ id }) => (
              <Select
                id={id}
                value={keyType}
                onValueChange={setKeyType}
                options={(data?.keyTypes ?? ['rsa-2048', 'rsa-4096', 'ecdsa-prime256v1', 'ecdsa-secp384r1']).map(k => ({ value: k, label: k }))}
              />
            )}
          </Field>
          {tab !== 'keys' && (
            <Field label={tr(locale, 'Domain names (comma-separated)', 'النطاقات (مفصولة بفاصلة)')} required>
              {({ id }) => (
                <Input
                  id={id}
                  value={namesInput}
                  onChange={(e) => setNamesInput(e.target.value)}
                  placeholder="example.com, www.example.com"
                  technicalLtr
                  required
                />
              )}
            </Field>
          )}
          <Field label={tr(locale, 'Friendly label', 'التسمية')}>
            {({ id }) => (
              <Input
                id={id}
                value={labelInput}
                onChange={(e) => setLabelInput(e.target.value)}
                placeholder={tr(locale, 'Optional description', 'وصف اختياري')}
              />
            )}
          </Field>
          <div className="flex justify-end gap-3 pt-2">
            <Button variant="secondary" onClick={() => setCreateOpen(false)} disabled={submitting}>{t('common.cancel')}</Button>
            <Button type="submit" variant="primary" loading={submitting}>{t('common.create')}</Button>
          </div>
        </form>
      </Dialog>

      <Dialog
        open={pemView !== null}
        onOpenChange={(open) => { if (!open) setPemView(null) }}
        title={pemView ? `${tr(locale, 'PEM content', 'محتوى PEM')}: ${pemView.id}` : ''}
      >
        {pemView && (
          <div className="space-y-4">
            <pre dir="ltr" className="rounded-control bg-code text-code-text p-4 font-mono text-[12px] overflow-x-auto max-h-80">
              {pemView.pem}
            </pre>
            <div className="flex justify-end gap-2">
              <Button
                variant="secondary"
                size="sm"
                leadingIcon={<Copy className="size-3.5" />}
                onClick={() => {
                  void navigator.clipboard?.writeText(pemView.pem)
                  pushToast({ title: tr(locale, 'Copied to clipboard', 'تم النسخ للحافظة'), tone: 'ok' })
                }}
              >
                {tr(locale, 'Copy PEM', 'نسخ PEM')}
              </Button>
              <Button variant="primary" size="sm" onClick={() => setPemView(null)}>{t('common.close')}</Button>
            </div>
          </div>
        )}
      </Dialog>

      <ConfirmDialog
        open={deleteTarget !== null}
        onOpenChange={(open) => { if (!open) setDeleteTarget(null) }}
        title={t('common.delete')}
        description={tr(locale, 'This SSL file is deleted from the store. This cannot be undone.', 'يُحذف ملف SSL هذا من المخزن، ولا يمكن التراجع.')}
        targetLabel={deleteTarget?.id}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={async () => {
          if (!deleteTarget || !base) return
          await apiDelete(`${base}/${deleteTarget.segment}/${deleteTarget.id}`, { modifiedAt: deleteTarget.modifiedAt })
          pushToast({ title: tr(locale, 'Deleted', 'تم الحذف'), tone: 'ok' })
          await load()
        }}
      />
    </>
  )

  return { ready: data !== null && data !== undefined, loading, error, reload: load, createAction, view }
}
