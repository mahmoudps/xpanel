import { Copy, Plus, Trash2 } from 'lucide-react'
import { useEffect, useMemo, useState, type FormEvent, type ReactNode } from 'react'
import { Bdi } from '../components/Bdi.tsx'
import { Button } from '../components/Button.tsx'
import { Form } from '../components/Form.tsx'
import { ConfirmDialog } from '../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../components/DataTable.tsx'
import { Dialog } from '../components/Dialog.tsx'
import { Field } from '../components/Field.tsx'
import { Input } from '../components/Input.tsx'
import { Select } from '../components/Select.tsx'
import { StatusBadge } from '../components/StatusBadge.tsx'
import { Tabs } from '../components/Tabs.tsx'
import { useToast } from '../components/Toast.tsx'
import { apiDelete, apiGet, apiPost } from '../lib/api-client.ts'
import { formatDateTime, formatNumber, toAsciiDigits } from '../lib/formatters.ts'
import { loadNamespace, translate, useI18n } from '../lib/i18n.tsx'
import { useLiveResource } from '../lib/live-resource.ts'
import { stateLabel } from '../lib/state-labels.ts'
import { formatApiError, FormattedTime, TechnicalCode } from './xpanel/ops/shared.tsx'

await loadNamespace('sslStore')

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

const DELETE_TITLE = {
  keys: 'sslStore.deletePrivateKey',
  csrs: 'sslStore.deleteCsr',
  certificates: 'sslStore.deleteCertificate',
} as const

function certExpiryTone(notAfter: string): 'ok' | 'warn' | 'bad' {
  const ms = Date.parse(notAfter) - Date.now()
  if (!Number.isFinite(ms) || ms <= 0) return 'bad'
  if (ms <= 30 * 86_400_000) return 'warn'
  return 'ok'
}

/** A certificate's end date; once it has passed, a word says so, not the colour alone. */
export function CertExpiry({ notAfter }: { readonly notAfter: string }) {
  const { locale } = useI18n()
  const date = formatDateTime(notAfter, locale)
  if (!(Date.parse(notAfter) <= Date.now())) return <StatusBadge tone={certExpiryTone(notAfter)} label={date} />
  return (
    <span className="inline-flex flex-wrap items-center gap-2">
      <StatusBadge tone="bad" label={stateLabel(locale, 'expired')} />
      <Bdi>{date}</Bdi>
    </span>
  )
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
      header: translate(locale, 'sslStore.keyIdLabel'),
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
      header: translate(locale, 'sslStore.algorithm'),
      cell: r => (
        <Bdi>{toAsciiDigits(`${r.keyType?.toUpperCase() ?? '—'} ${r.bits ? `${r.bits}b` : r.curve ?? ''}`.trim())}</Bdi>
      ),
      mobileRole: 'metric',
    },
    {
      id: 'modified',
      header: translate(locale, 'sslStore.modified'),
      cell: r => <FormattedTime value={r.modifiedAt} locale={locale} />,
      sortValue: r => r.modifiedAt,
      mobileRole: 'secondary',
    },
  ], [locale])

  const keyActions: readonly RowAction<SslKeyItem>[] = [
    {
      id: 'view',
      action: r => (
        <Button variant="secondary" size="sm" onClick={() => { void viewPem('keys', r.id) }}>
          {translate(locale, 'sslStore.viewPem')}
        </Button>
      ),
    },
    {
      id: 'delete',
      action: r => (
        <Button
          variant="danger"
          size="sm"
          iconOnly
          aria-label={t('common.delete')}
          onClick={() => setDeleteTarget({ segment: 'keys', id: r.id, modifiedAt: r.modifiedAt })}
        >
          <Trash2 className="size-3.5" aria-hidden="true" />
        </Button>
      ),
    },
  ]

  const csrCols = useMemo<DataTableColumn<SslCsrItem>[]>(() => [
    {
      id: 'cn',
      header: translate(locale, 'sslStore.commonNameDomains'),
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
      header: translate(locale, 'sslStore.modified'),
      cell: r => <FormattedTime value={r.modifiedAt} locale={locale} />,
      sortValue: r => r.modifiedAt,
      mobileRole: 'secondary',
    },
  ], [locale])

  const csrActions: readonly RowAction<SslCsrItem>[] = [
    {
      id: 'view',
      action: r => (
        <Button variant="secondary" size="sm" onClick={() => { void viewPem('csrs', r.id) }}>
          {translate(locale, 'sslStore.viewPem')}
        </Button>
      ),
    },
    {
      id: 'delete',
      action: r => (
        <Button
          variant="danger"
          size="sm"
          iconOnly
          aria-label={t('common.delete')}
          onClick={() => setDeleteTarget({ segment: 'csrs', id: r.id, modifiedAt: r.modifiedAt })}
        >
          <Trash2 className="size-3.5" aria-hidden="true" />
        </Button>
      ),
    },
  ]

  const certCols = useMemo<DataTableColumn<SslCertificateItem>[]>(() => [
    {
      id: 'cn',
      header: translate(locale, 'sslStore.certificate'),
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
      header: translate(locale, 'sslStore.issuer'),
      cell: r => <Bdi>{r.issuer ?? '—'}</Bdi>,
      mobileRole: 'secondary',
    },
    {
      id: 'expires',
      header: translate(locale, 'sslStore.expires'),
      cell: r => r.notAfter ? <CertExpiry notAfter={r.notAfter} /> : <span>—</span>,
      mobileRole: 'metric',
    },
  ], [locale])

  const certActions: readonly RowAction<SslCertificateItem>[] = [
    {
      id: 'use',
      action: r => certificateAction?.(r),
    },
    {
      id: 'view',
      action: r => (
        <Button variant="secondary" size="sm" onClick={() => { void viewPem('certificates', r.id) }}>
          {translate(locale, 'sslStore.viewPem')}
        </Button>
      ),
    },
    {
      id: 'delete',
      action: r => (
        <Button
          variant="danger"
          size="sm"
          iconOnly
          aria-label={t('common.delete')}
          onClick={() => setDeleteTarget({ segment: 'certificates', id: r.id, modifiedAt: r.modifiedAt })}
        >
          <Trash2 className="size-3.5" aria-hidden="true" />
        </Button>
      ),
    },
  ]

  const createAction = {
    label: tab === 'keys'
      ? translate(locale, 'sslStore.generateKey')
      : tab === 'csrs'
        ? translate(locale, 'sslStore.generateCsr')
        : translate(locale, 'sslStore.generateSelfsigned'),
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
              label: `${translate(locale, 'sslStore.privateKeys')} (${formatNumber(data.keys.length, locale)})`,
              content: <DataTable rows={data.keys} columns={keyCols} rowActions={keyActions} getRowId={r => r.id} getRowLabel={r => r.label ?? r.id} />,
            },
            {
              value: 'csrs',
              label: `${translate(locale, 'sslStore.csrs')} (${formatNumber(data.csrs.length, locale)})`,
              content: <DataTable rows={data.csrs} columns={csrCols} rowActions={csrActions} getRowId={r => r.id} getRowLabel={r => r.commonName ?? r.id} />,
            },
            {
              value: 'certificates',
              label: `${translate(locale, 'sslStore.certificates')} (${formatNumber(data.certificates.length, locale)})`,
              content: <DataTable rows={data.certificates} columns={certCols} rowActions={certActions} getRowId={r => r.id} getRowLabel={r => r.commonName ?? r.id} />,
            },
          ]}
        />
      )}

      <Dialog
        open={createOpen}
        onOpenChange={setCreateOpen}
        title={tab === 'keys'
          ? translate(locale, 'sslStore.generatePrivateKey')
          : tab === 'csrs'
            ? translate(locale, 'sslStore.generateCsrTitle')
            : translate(locale, 'sslStore.generateSelfsignedCertificate')}
      >
        <Form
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
              pushToast({ title: translate(locale, 'sslStore.createdSslStorage'), tone: 'ok' })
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
          <Field label={translate(locale, 'sslStore.keyType')} required>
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
            <Field label={translate(locale, 'sslStore.domainNamesCommaseparated')} required>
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
          <Field label={translate(locale, 'sslStore.friendlyLabel')}>
            {({ id }) => (
              <Input
                id={id}
                value={labelInput}
                onChange={(e) => setLabelInput(e.target.value)}
                placeholder={translate(locale, 'sslStore.optionalDescription')}
              />
            )}
          </Field>
          <div className="flex justify-end gap-3 pt-2">
            <Button variant="secondary" onClick={() => setCreateOpen(false)} disabled={submitting}>{t('common.cancel')}</Button>
            <Button type="submit" variant="primary" loading={submitting}>{t('common.create')}</Button>
          </div>
        </Form>
      </Dialog>

      <Dialog
        open={pemView !== null}
        onOpenChange={(open) => { if (!open) setPemView(null) }}
        title={pemView ? `${translate(locale, 'sslStore.pemContent')}: ${pemView.id}` : ''}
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
                  pushToast({ title: translate(locale, 'sslStore.copiedClipboard'), tone: 'ok' })
                }}
              >
                {translate(locale, 'sslStore.copyPem')}
              </Button>
              <Button variant="primary" size="sm" onClick={() => setPemView(null)}>{t('common.close')}</Button>
            </div>
          </div>
        )}
      </Dialog>

      <ConfirmDialog
        reversible={false}
        open={deleteTarget !== null}
        onOpenChange={(open) => { if (!open) setDeleteTarget(null) }}
        title={translate(locale, deleteTarget ? DELETE_TITLE[deleteTarget.segment] : 'common.delete')}
        description={translate(locale, 'sslStore.sslFileDeletedStoreCannot')}
        targetLabel={deleteTarget?.id ?? ''}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={async () => {
          if (!deleteTarget || !base) return
          await apiDelete(`${base}/${deleteTarget.segment}/${deleteTarget.id}`, { modifiedAt: deleteTarget.modifiedAt })
          pushToast({ title: translate(locale, 'sslStore.deleted'), tone: 'ok' })
          await load()
        }}
      />
    </>
  )

  return { ready: data !== null && data !== undefined, loading, error, reload: load, createAction, view }
}
