import { ArrowRight, Plus, RefreshCw, Settings2, Trash2 } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Button } from '../../../components/Button.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableBulkAction, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiDelete, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { formatDateTime } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import {
  ApplicationBadge,
  EmailPageShell,
  extractDomainList,
  getErrorDetail,
  LtrCode,
  useEmailTx,
} from './shared.tsx'
import type { DomainItem, WorkspacePageProps } from './types.ts'

interface ForwarderRecord {
  readonly id: string
  readonly accountId: string
  readonly sourceAddress: string
  readonly action?: 'forward' | 'reject'
  readonly destinations: readonly string[]
  readonly rejectMessage?: string
  readonly createdAt: string
  readonly application?: { readonly state?: string }
}

interface DomainForwarderRecord {
  readonly id: string
  readonly accountId: string
  readonly sourceDomain: string
  readonly targetDomain: string
  readonly createdAt: string
  readonly application?: { readonly state?: string }
}

interface DefaultAddressRecord {
  readonly domain: string
  readonly kind: 'reject' | 'forward' | 'discard'
  readonly destination: string | null
  readonly updatedAt: string | null
  readonly application?: { readonly state?: string }
}

export function ForwardersPage(props: WorkspacePageProps) {
  const { t } = useI18n()
  const { locale, tx } = useEmailTx()
  const { pushToast } = useToast()

  const [activeTab, setActiveTab] = useState('address')
  const { data, loading, error: loadError, reload: loadAll } = useLiveResource(async (signal) => {
    const [fwdRes, domFwdRes, defRes, domainsRes] = await Promise.all([
      apiGet<{ forwarders?: ForwarderRecord[] }>('/api/mail/forwarders', { signal }),
      apiGet<{ domainForwarders?: DomainForwarderRecord[] }>('/api/mail/domain-forwarders', { signal }),
      apiGet<{ defaultAddresses?: DefaultAddressRecord[] }>('/api/mail/default-addresses', { signal }),
      apiGet<unknown>('/api/domains', { signal }),
    ])
    return {
      forwarders: Array.isArray(fwdRes.forwarders) ? fwdRes.forwarders : [],
      domainForwarders: Array.isArray(domFwdRes.domainForwarders) ? domFwdRes.domainForwarders : [],
      defaultAddresses: Array.isArray(defRes.defaultAddresses) ? defRes.defaultAddresses : [],
      domains: extractDomainList(domainsRes),
    }
  }, { topics: ['state', 'job'] })
  const error = useMemo(
    () => (loadError ? getErrorDetail(loadError, t('states.errorDefaultBody')) : null),
    [loadError, t],
  )
  const domains = useMemo<DomainItem[]>(() => data?.domains ?? [], [data])
  const forwarders = useMemo<ForwarderRecord[]>(() => data?.forwarders ?? [], [data])
  const domainForwarders = useMemo<DomainForwarderRecord[]>(() => data?.domainForwarders ?? [], [data])
  const defaultAddresses = useMemo<DefaultAddressRecord[]>(() => data?.defaultAddresses ?? [], [data])

  // Add address forwarder drawer
  const [addFwdOpen, setAddFwdOpen] = useState(false)
  const [fwdSource, setFwdSource] = useState('')
  const [fwdAction, setFwdAction] = useState<'forward' | 'reject'>('forward')
  const [fwdDestinations, setFwdDestinations] = useState('')
  const [fwdRejectMsg, setFwdRejectMsg] = useState('')
  const [fwdPending, setFwdPending] = useState(false)
  const [fwdError, setFwdError] = useState<string | null>(null)

  // Add domain forwarder drawer
  const [addDomOpen, setAddDomOpen] = useState(false)
  const [domSourceChoice, setDomSource] = useState('')
  const domSource = domSourceChoice || (domains[0]?.name ?? '')
  const [domTarget, setDomTarget] = useState('')
  const [domPending, setDomPending] = useState(false)
  const [domError, setDomError] = useState<string | null>(null)

  // Edit default address drawer
  const [editDefault, setEditDefault] = useState<DefaultAddressRecord | null>(null)
  const [defaultKind, setDefaultKind] = useState<'reject' | 'forward' | 'discard'>('reject')
  const [defaultDest, setDefaultDest] = useState('')
  const [defaultPending, setDefaultPending] = useState(false)
  const [defaultError, setDefaultError] = useState<string | null>(null)

  // Delete dialogs
  const [deleteFwd, setDeleteFwd] = useState<ForwarderRecord | null>(null)
  const [deleteDomFwd, setDeleteDomFwd] = useState<DomainForwarderRecord | null>(null)

  const handleCreateForwarder = async (e: React.FormEvent) => {
    e.preventDefault()
    if (fwdPending) return
    setFwdPending(true)
    setFwdError(null)
    try {
      if (fwdAction === 'reject') {
        await apiPost('/api/mail/forwarders', {
          sourceAddress: fwdSource.trim().toLowerCase(),
          action: 'reject',
          rejectMessage: fwdRejectMsg.trim(),
        })
      } else {
        const destinations = fwdDestinations
          .split(/[\n,;]+/)
          .map(s => s.trim().toLowerCase())
          .filter(Boolean)
        await apiPost('/api/mail/forwarders', {
          sourceAddress: fwdSource.trim().toLowerCase(),
          action: 'forward',
          destinations,
        })
      }
      pushToast({
        title: tx('Forwarder added', 'تمت إضافة الموحِّل'),
        description: fwdSource.trim().toLowerCase(),
        tone: 'ok',
      })
      setAddFwdOpen(false)
      setFwdSource('')
      setFwdDestinations('')
      setFwdRejectMsg('')
      await loadAll()
    } catch (err) {
      setFwdError(getErrorDetail(err, t('states.errorDefaultBody')).message)
    } finally {
      setFwdPending(false)
    }
  }

  const handleCreateDomainForwarder = async (e: React.FormEvent) => {
    e.preventDefault()
    if (domPending) return
    setDomPending(true)
    setDomError(null)
    try {
      await apiPost('/api/mail/domain-forwarders', {
        sourceDomain: domSource.trim().toLowerCase(),
        targetDomain: domTarget.trim().toLowerCase(),
      })
      pushToast({
        title: tx('Domain forwarder added', 'تمت إضافة محوّل النطاق'),
        description: `${domSource} -> ${domTarget.trim().toLowerCase()}`,
        tone: 'ok',
      })
      setAddDomOpen(false)
      setDomTarget('')
      await loadAll()
    } catch (err) {
      setDomError(getErrorDetail(err, t('states.errorDefaultBody')).message)
    } finally {
      setDomPending(false)
    }
  }

  const handleSaveDefaultAddress = async (e: React.FormEvent) => {
    e.preventDefault()
    if (!editDefault || defaultPending) return
    setDefaultPending(true)
    setDefaultError(null)
    try {
      await apiPut('/api/mail/default-addresses', {
        domain: editDefault.domain,
        kind: defaultKind,
        ...(defaultKind === 'forward' ? { destination: defaultDest.trim().toLowerCase() } : {}),
      })
      pushToast({
        title: tx('Default address updated', 'تم تحديث العنوان الافتراضي'),
        description: editDefault.domain,
        tone: 'ok',
      })
      setEditDefault(null)
      await loadAll()
    } catch (err) {
      setDefaultError(getErrorDetail(err, t('states.errorDefaultBody')).message)
    } finally {
      setDefaultPending(false)
    }
  }

  const fwdBulkActions = useMemo<DataTableBulkAction<ForwarderRecord>[]>(() => [
    {
      id: 'delete',
      label: t('common.delete'),
      variant: 'danger',
      onAction: (selected) => {
        void (async () => {
          for (const row of selected) {
            await apiDelete(`/api/mail/forwarders/${encodeURIComponent(row.id)}`)
          }
          pushToast({ title: tx('Forwarders deleted', 'تم حذف الموحِّلات'), tone: 'ok' })
          await loadAll()
        })()
      },
    },
  ], [t, tx, pushToast, loadAll])

  const fwdColumns = useMemo<DataTableColumn<ForwarderRecord>[]>(() => [
    {
      id: 'source',
      header: tx('Source address', 'العنوان المصدر'),
      sortValue: row => row.sourceAddress,
      mobileRole: 'primary',
      cell: row => (
        <span className="font-medium text-text break-all">
          <LtrCode>{row.sourceAddress}</LtrCode>
        </span>
      ),
    },
    {
      id: 'target',
      header: tx('Action / Destinations', 'الإجراء / الوجهات'),
      mobileRole: 'secondary',
      cell: row =>
        row.action === 'reject' ? (
          <div className="flex flex-wrap items-center gap-2">
            <StatusBadge tone="bad" label={tx('Reject', 'رفض')} />
            <span className="text-[13px] text-text-2 break-all">
              <LtrCode>{row.rejectMessage ?? ''}</LtrCode>
            </span>
          </div>
        ) : (
          <div className="flex flex-wrap items-center gap-1.5">
            <ArrowRight className="size-3.5 text-muted shrink-0 rtl:-scale-x-100" aria-hidden="true" />
            <span className="text-[13px] text-text break-all">
              <LtrCode>{row.destinations.join(', ')}</LtrCode>
            </span>
          </div>
        ),
    },
    {
      id: 'created',
      header: tx('Created', 'تاريخ الإنشاء'),
      sortValue: row => row.createdAt,
      cell: row => (
        <span className="text-[13px] text-muted tabular-nums" data-ds-ts="true">
          <LtrCode>{formatDateTime(row.createdAt, locale)}</LtrCode>
        </span>
      ),
    },
    {
      id: 'state',
      header: t('common.status'),
      mobileRole: 'metric',
      cell: row => <ApplicationBadge state={row.application?.state ?? 'pending'} />,
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <Button
          variant="ghost"
          size="sm"
          leadingIcon={<Trash2 className="size-3.5 text-bad" />}
          onClick={() => setDeleteFwd(row)}
        >
          {t('common.delete')}
        </Button>
      ),
    },
  ], [t, tx, locale])

  const domFwdColumns = useMemo<DataTableColumn<DomainForwarderRecord>[]>(() => [
    {
      id: 'source',
      header: tx('Source domain', 'النطاق المصدر'),
      sortValue: row => row.sourceDomain,
      mobileRole: 'primary',
      cell: row => (
        <span className="font-medium text-text">
          <LtrCode>{row.sourceDomain}</LtrCode>
        </span>
      ),
    },
    {
      id: 'target',
      header: tx('Target domain', 'النطاق الهدف'),
      sortValue: row => row.targetDomain,
      mobileRole: 'secondary',
      cell: row => (
        <div className="flex items-center gap-2">
          <ArrowRight className="size-3.5 text-muted shrink-0 rtl:-scale-x-100" aria-hidden="true" />
          <LtrCode>{row.targetDomain}</LtrCode>
        </div>
      ),
    },
    {
      id: 'state',
      header: t('common.status'),
      mobileRole: 'metric',
      cell: row => <ApplicationBadge state={row.application?.state ?? 'pending'} />,
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <Button
          variant="ghost"
          size="sm"
          leadingIcon={<Trash2 className="size-3.5 text-bad" />}
          onClick={() => setDeleteDomFwd(row)}
        >
          {t('common.delete')}
        </Button>
      ),
    },
  ], [t, tx])

  const defaultColumns = useMemo<DataTableColumn<DefaultAddressRecord>[]>(() => [
    {
      id: 'domain',
      header: tx('Domain', 'النطاق'),
      sortValue: row => row.domain,
      mobileRole: 'primary',
      cell: row => <span className="font-medium text-text"><LtrCode>{row.domain}</LtrCode></span>,
    },
    {
      id: 'behavior',
      header: tx('Unrouted mail handling', 'معالجة الرسائل غير المعرفة'),
      mobileRole: 'secondary',
      cell: row =>
        row.kind === 'forward' ? (
          <div className="flex flex-wrap items-center gap-2">
            <StatusBadge tone="info" label={tx('Forward', 'توجيه')} />
            <LtrCode>{row.destination ?? ''}</LtrCode>
          </div>
        ) : row.kind === 'discard' ? (
          <StatusBadge tone="warn" label={tx('Discard silently', 'حذف صامت')} />
        ) : (
          <StatusBadge tone="ok" label={tx('Reject with error', 'رفض مع رسالة خطأ')} />
        ),
    },
    {
      id: 'state',
      header: t('common.status'),
      mobileRole: 'metric',
      cell: row => <ApplicationBadge state={row.application?.state ?? 'applied'} />,
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <Button
          variant="secondary"
          size="sm"
          leadingIcon={<Settings2 className="size-3.5" />}
          onClick={() => {
            setEditDefault(row)
            setDefaultKind(row.kind)
            setDefaultDest(row.destination ?? '')
            setDefaultError(null)
          }}
        >
          {t('common.edit')}
        </Button>
      ),
    },
  ], [t, tx])

  const primaryAction =
    activeTab === 'domain'
      ? {
          label: tx('Add domain forwarder', 'إضافة محوّل نطاق'),
          icon: <Plus className="size-4" />,
          disabled: domains.length === 0,
          onClick: () => {
            setDomError(null)
            setAddDomOpen(true)
          },
        }
      : activeTab === 'address'
        ? {
            label: tx('Add forwarder', 'إضافة موحِّل'),
            icon: <Plus className="size-4" />,
            disabled: domains.length === 0,
            onClick: () => {
              setFwdError(null)
              setAddFwdOpen(true)
            },
          }
        : undefined

  return (
    <EmailPageShell
      {...props}
      primaryAction={primaryAction}
      secondaryActions={[
        {
          id: 'refresh',
          label: t('common.refresh'),
          icon: <RefreshCw className="size-4" />,
          onSelect: () => {
            void loadAll()
          },
        },
      ]}
    >
      {loading ? (
        <TableSkeleton rows={5} columns={4} />
      ) : error ? (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={loadAll}
        />
      ) : (
        <Tabs
          value={activeTab}
          onValueChange={setActiveTab}
          items={[
            {
              value: 'address',
              label: tx('Email forwarders', 'محوّلات البريد'),
              content: (
                <DataTable
                  rows={forwarders}
                  columns={fwdColumns}
                  getRowId={r => r.id}
                  getRowLabel={r => r.sourceAddress}
                  selectable
                  bulkActions={fwdBulkActions}
                  searchable
                  searchPlaceholder={tx('Search forwarders...', 'ابحث في المحوّلات...')}
                  searchMatcher={(r, q) =>
                    r.sourceAddress.toLowerCase().includes(q) ||
                    r.destinations.some(d => d.toLowerCase().includes(q))
                  }
                  emptyTitle={tx('No email forwarders configured', 'لا توجد محوّلات بريد')}
                  emptyDescription={tx(
                    'Forward incoming mail from an address to external or local recipients.',
                    'قم بتوجيه الرسائل الواردة من عنوان إلى مستلمين محليين أو خارجيين.',
                  )}
                />
              ),
            },
            {
              value: 'domain',
              label: tx('Domain forwarders', 'محوّلات النطاقات'),
              content: (
                <DataTable
                  rows={domainForwarders}
                  columns={domFwdColumns}
                  getRowId={r => r.id}
                  getRowLabel={r => r.sourceDomain}
                  searchable
                  searchPlaceholder={tx('Search domain forwarders...', 'ابحث في محوّلات النطاقات...')}
                  searchMatcher={(r, q) =>
                    r.sourceDomain.toLowerCase().includes(q) || r.targetDomain.toLowerCase().includes(q)
                  }
                  emptyTitle={tx('No domain forwarders configured', 'لا توجد محوّلات نطاقات')}
                  emptyDescription={tx(
                    'Forward all unrouted addresses of a domain to the matching user on another domain.',
                    'توجيه جميع العناوين غير المعرفة في نطاق إلى العنوان المقابل في نطاق آخر.',
                  )}
                />
              ),
            },
            {
              value: 'default',
              label: tx('Default address', 'العنوان الافتراضي'),
              content: (
                <DataTable
                  rows={defaultAddresses}
                  columns={defaultColumns}
                  getRowId={r => r.domain}
                  getRowLabel={r => r.domain}
                  searchable
                  searchPlaceholder={tx('Search domains...', 'ابحث في النطاقات...')}
                  searchMatcher={(r, q) => r.domain.toLowerCase().includes(q)}
                  emptyTitle={tx('No domains found', 'لا توجد نطاقات')}
                />
              ),
            },
          ]}
        />
      )}

      {/* Add Address Forwarder Drawer */}
      <Drawer
        open={addFwdOpen}
        onOpenChange={setAddFwdOpen}
        title={tx('Add email forwarder', 'إضافة محوّل بريد')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setAddFwdOpen(false)} disabled={fwdPending}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" form="add-forwarder-form" variant="primary" loading={fwdPending}>
              {tx('Add forwarder', 'إضافة المحوّل')}
            </Button>
          </>
        }
      >
        <form id="add-forwarder-form" className="ds-form" onSubmit={e => { void handleCreateForwarder(e) }}>
          <Field
            label={tx('Source address', 'العنوان المصدر')}
            required
            hint={tx('Must use one of your hosted domains.', 'يجب أن يستخدم أحد نطاقات حسابك.')}
          >
            {({ id }) => (
              <Input
                id={id}
                type="email"
                technicalLtr
                value={fwdSource}
                onChange={e => setFwdSource(e.target.value)}
                placeholder={domains[0] ? `alias@${domains[0].name}` : 'alias@example.com'}
                required
              />
            )}
          </Field>

          <Field label={tx('Action', 'الإجراء')}>
            {({ id }) => (
              <Select
                id={id}
                value={fwdAction}
                onValueChange={v => setFwdAction(v === 'reject' ? 'reject' : 'forward')}
                options={[
                  { value: 'forward', label: tx('Forward to destination addresses', 'توجيه إلى عناوين وجهة') },
                  { value: 'reject', label: tx('Reject with SMTP error', 'رفض مع رسالة خطأ') },
                ]}
              />
            )}
          </Field>

          {fwdAction === 'forward' ? (
            <Field
              label={tx('Destination addresses', 'عناوين الوجهة')}
              required
              hint={tx('Separate multiple addresses with commas or new lines.', 'افصل بين العناوين بفواصل أو أسطر جديدة.')}
            >
              {({ id }) => (
                <textarea
                  id={id}
                  rows={3}
                  dir="ltr"
                  className="ds-input font-mono"
                  value={fwdDestinations}
                  onChange={e => setFwdDestinations(e.target.value)}
                  placeholder="team@example.com"
                  required
                />
              )}
            </Field>
          ) : (
            <Field
              label={tx('Rejection message', 'رسالة الرفض')}
              required
              hint={tx('Up to 200 printable ASCII characters.', 'حتى 200 حرف إنجليزي قياسي.')}
            >
              {({ id }) => (
                <Input
                  id={id}
                  technicalLtr
                  maxLength={200}
                  value={fwdRejectMsg}
                  onChange={e => setFwdRejectMsg(e.target.value)}
                  placeholder={tx('This address is no longer monitored', 'لم يعد هذا العنوان قيد المتابعة')}
                  required
                />
              )}
            </Field>
          )}
          {fwdError && <ErrorState message={fwdError} />}
        </form>
      </Drawer>

      {/* Add Domain Forwarder Drawer */}
      <Drawer
        open={addDomOpen}
        onOpenChange={setAddDomOpen}
        title={tx('Add domain forwarder', 'إضافة محوّل نطاق')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setAddDomOpen(false)} disabled={domPending}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" form="add-domain-forwarder-form" variant="primary" loading={domPending}>
              {tx('Add domain forwarder', 'إضافة محوّل النطاق')}
            </Button>
          </>
        }
      >
        <form id="add-domain-forwarder-form" className="ds-form" onSubmit={e => { void handleCreateDomainForwarder(e) }}>
          <Field label={tx('Source domain', 'النطاق المصدر')} required>
            {({ id }) => (
              <Select
                id={id}
                value={domSource}
                onValueChange={setDomSource}
                options={domains.map(d => ({ value: d.name, label: d.name }))}
              />
            )}
          </Field>
          <Field label={tx('Target domain', 'النطاق الهدف')} required>
            {({ id }) => (
              <Input
                id={id}
                technicalLtr
                value={domTarget}
                onChange={e => setDomTarget(e.target.value)}
                placeholder="destination.example.com"
                required
              />
            )}
          </Field>
          {domError && <ErrorState message={domError} />}
        </form>
      </Drawer>

      {/* Edit Default Address Drawer */}
      <Drawer
        open={Boolean(editDefault)}
        onOpenChange={(open) => {
          if (!open) setEditDefault(null)
        }}
        title={tx('Default address policy', 'سياسة العنوان الافتراضي')}
        description={editDefault?.domain}
        footer={
          <>
            <Button variant="secondary" onClick={() => setEditDefault(null)} disabled={defaultPending}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" form="default-address-form" variant="primary" loading={defaultPending}>
              {t('common.save')}
            </Button>
          </>
        }
      >
        <form id="default-address-form" className="ds-form" onSubmit={e => { void handleSaveDefaultAddress(e) }}>
          <Field label={tx('Behavior for unrouted addresses', 'السلوك للعناوين غير المعرفة')}>
            {({ id }) => (
              <Select
                id={id}
                value={defaultKind}
                onValueChange={v => setDefaultKind(v as 'reject' | 'forward' | 'discard')}
                options={[
                  { value: 'reject', label: tx('Reject with error (recommended)', 'رفض مع خطأ (موصى به)') },
                  { value: 'forward', label: tx('Forward to an email address', 'توجيه إلى عنوان بريد') },
                  { value: 'discard', label: tx('Discard silently', 'حذف صامت') },
                ]}
              />
            )}
          </Field>

          {defaultKind === 'forward' && (
            <Field label={tx('Forward destination', 'عنوان الوجهة')} required>
              {({ id }) => (
                <Input
                  id={id}
                  type="email"
                  technicalLtr
                  value={defaultDest}
                  onChange={e => setDefaultDest(e.target.value)}
                  placeholder="catchall@example.com"
                  required
                />
              )}
            </Field>
          )}
          {defaultError && <ErrorState message={defaultError} />}
        </form>
      </Drawer>

      {/* Delete Address Forwarder */}
      <ConfirmDialog
        reversible={false}
        open={Boolean(deleteFwd)}
        onOpenChange={(open) => {
          if (!open) setDeleteFwd(null)
        }}
        title={tx('Delete forwarder', 'حذف الموحِّل')}
        description={tx('Mail sent to this address is no longer forwarded. This cannot be undone, but you can add the forwarder again.', 'لن يُعاد توجيه البريد المرسل إلى هذا العنوان. لا يمكن التراجع، لكن يمكنك إضافة الموحِّل من جديد.')}
        targetLabel={deleteFwd?.sourceAddress ?? ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!deleteFwd) return
          await apiDelete(`/api/mail/forwarders/${encodeURIComponent(deleteFwd.id)}`)
          pushToast({ title: tx('Forwarder deleted', 'تم حذف الموحِّل'), description: deleteFwd.sourceAddress, tone: 'ok' })
          await loadAll()
        }}
      />

      {/* Delete Domain Forwarder */}
      <ConfirmDialog
        reversible={false}
        open={Boolean(deleteDomFwd)}
        onOpenChange={(open) => {
          if (!open) setDeleteDomFwd(null)
        }}
        title={tx('Delete domain forwarder', 'حذف محوّل النطاق')}
        description={tx('Unrouted mail of this domain is no longer forwarded to the target domain. This cannot be undone, but you can add the forwarder again.', 'لن يُعاد توجيه بريد هذا النطاق غير المعرّف إلى النطاق الهدف. لا يمكن التراجع، لكن يمكنك إضافة المحوّل من جديد.')}
        targetLabel={deleteDomFwd ? `${deleteDomFwd.sourceDomain} -> ${deleteDomFwd.targetDomain}` : ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!deleteDomFwd) return
          await apiDelete(`/api/mail/domain-forwarders/${encodeURIComponent(deleteDomFwd.id)}`)
          pushToast({ title: tx('Domain forwarder deleted', 'تم حذف محوّل النطاق'), tone: 'ok' })
          await loadAll()
        }}
      />
    </EmailPageShell>
  )
}
