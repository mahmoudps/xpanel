import { ArrowRight, Plus, RefreshCw, Settings2, Trash2 } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Button } from '../../../components/Button.tsx'
import { Form } from '../../../components/Form.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableBulkAction, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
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
} from './shared.tsx'
import type { DomainItem, WorkspacePageProps } from './types.ts'
import './messages.ts'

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
  const { locale, t } = useI18n()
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
        title: t('xpanelEmail.forwarders.forwarderAdded'),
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
        title: t('xpanelEmail.forwarders.domainForwarderAdded'),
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
        title: t('xpanelEmail.forwarders.defaultAddressUpdated'),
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
          pushToast({ title: t('xpanelEmail.forwarders.forwardersDeleted'), tone: 'ok' })
          await loadAll()
        })()
      },
    },
  ], [t, pushToast, loadAll])

  const fwdColumns = useMemo<DataTableColumn<ForwarderRecord>[]>(() => [
    {
      id: 'source',
      header: t('xpanelEmail.forwarders.sourceAddress'),
      sortValue: row => row.sourceAddress,
      mobileRole: 'primary',
      cell: row => (
        <span className="font-medium text-text wrap-anywhere">
          <LtrCode>{row.sourceAddress}</LtrCode>
        </span>
      ),
    },
    {
      id: 'target',
      header: t('xpanelEmail.forwarders.actionDestinations'),
      mobileRole: 'secondary',
      cell: row =>
        row.action === 'reject' ? (
          <div className="flex flex-wrap items-center gap-2">
            <StatusBadge tone="bad" label={t('xpanelEmail.forwarders.reject')} />
            <span className="text-[13px] text-text-2 wrap-anywhere">
              <LtrCode>{row.rejectMessage ?? ''}</LtrCode>
            </span>
          </div>
        ) : (
          <div className="flex flex-wrap items-center gap-1.5">
            <ArrowRight className="size-3.5 text-muted shrink-0 rtl:-scale-x-100" aria-hidden="true" />
            <span className="text-[13px] text-text wrap-anywhere">
              <LtrCode>{row.destinations.join(', ')}</LtrCode>
            </span>
          </div>
        ),
    },
    {
      id: 'created',
      header: t('xpanelEmail.forwarders.created'),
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
  ], [t, locale])

  const fwdActions: readonly RowAction<ForwarderRecord>[] = [
    {
      id: 'delete',
      action: row => (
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
  ]

  const domFwdColumns = useMemo<DataTableColumn<DomainForwarderRecord>[]>(() => [
    {
      id: 'source',
      header: t('xpanelEmail.forwarders.sourceDomain'),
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
      header: t('xpanelEmail.forwarders.targetDomain'),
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
  ], [t])

  const domFwdActions: readonly RowAction<DomainForwarderRecord>[] = [
    {
      id: 'delete',
      action: row => (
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
  ]

  const defaultColumns = useMemo<DataTableColumn<DefaultAddressRecord>[]>(() => [
    {
      id: 'domain',
      header: t('xpanelEmail.common.domain'),
      sortValue: row => row.domain,
      mobileRole: 'primary',
      cell: row => <span className="font-medium text-text"><LtrCode>{row.domain}</LtrCode></span>,
    },
    {
      id: 'behavior',
      header: t('xpanelEmail.forwarders.unroutedMailHandling'),
      mobileRole: 'secondary',
      cell: row =>
        row.kind === 'forward' ? (
          <div className="flex flex-wrap items-center gap-2">
            <StatusBadge tone="info" label={t('xpanelEmail.forwarders.forward')} />
            <LtrCode>{row.destination ?? ''}</LtrCode>
          </div>
        ) : row.kind === 'discard' ? (
          <StatusBadge tone="warn" label={t('xpanelEmail.forwarders.discardSilently')} />
        ) : (
          <StatusBadge tone="ok" label={t('xpanelEmail.forwarders.rejectError')} />
        ),
    },
    {
      id: 'state',
      header: t('common.status'),
      mobileRole: 'metric',
      cell: row => <ApplicationBadge state={row.application?.state ?? 'applied'} />,
    },
  ], [t])

  const defaultActions: readonly RowAction<DefaultAddressRecord>[] = [
    {
      id: 'edit',
      action: row => (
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
  ]

  const primaryAction =
    activeTab === 'domain'
      ? {
          label: t('xpanelEmail.forwarders.addDomainForwarder'),
          icon: <Plus className="size-4" />,
          disabled: domains.length === 0,
          onClick: () => {
            setDomError(null)
            setAddDomOpen(true)
          },
        }
      : activeTab === 'address'
        ? {
            label: t('xpanelEmail.forwarders.addForwarder'),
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
              label: t('xpanelEmail.forwarders.emailForwarders'),
              content: (
                <DataTable
                  rows={forwarders}
                  columns={fwdColumns}
                  rowActions={fwdActions}
                  getRowId={r => r.id}
                  getRowLabel={r => r.sourceAddress}
                  selectable
                  bulkActions={fwdBulkActions}
                  searchable
                  searchPlaceholder={t('xpanelEmail.forwarders.searchForwarders')}
                  searchMatcher={(r, q) =>
                    r.sourceAddress.toLowerCase().includes(q) ||
                    r.destinations.some(d => d.toLowerCase().includes(q))
                  }
                  emptyTitle={t('xpanelEmail.forwarders.noEmailForwardersConfigured')}
                  emptyDescription={t('xpanelEmail.forwarders.forwardIncomingMailAddressExternal')}
                />
              ),
            },
            {
              value: 'domain',
              label: t('xpanelEmail.forwarders.domainForwarders'),
              content: (
                <DataTable
                  rows={domainForwarders}
                  columns={domFwdColumns}
                  rowActions={domFwdActions}
                  getRowId={r => r.id}
                  getRowLabel={r => r.sourceDomain}
                  searchable
                  searchPlaceholder={t('xpanelEmail.forwarders.searchDomainForwarders')}
                  searchMatcher={(r, q) =>
                    r.sourceDomain.toLowerCase().includes(q) || r.targetDomain.toLowerCase().includes(q)
                  }
                  emptyTitle={t('xpanelEmail.forwarders.noDomainForwardersConfigured')}
                  emptyDescription={t('xpanelEmail.forwarders.forwardAllUnroutedAddressesDomain')}
                />
              ),
            },
            {
              value: 'default',
              label: t('xpanelEmail.forwarders.defaultAddress'),
              content: (
                <DataTable
                  rows={defaultAddresses}
                  columns={defaultColumns}
                  rowActions={defaultActions}
                  getRowId={r => r.domain}
                  getRowLabel={r => r.domain}
                  searchable
                  searchPlaceholder={t('xpanelEmail.common.searchDomains')}
                  searchMatcher={(r, q) => r.domain.toLowerCase().includes(q)}
                  emptyTitle={t('xpanelEmail.forwarders.noDomainsFound')}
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
        title={t('xpanelEmail.forwarders.addEmailForwarder')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setAddFwdOpen(false)} disabled={fwdPending}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" form="add-forwarder-form" variant="primary" loading={fwdPending}>
              {t('xpanelEmail.forwarders.addForwarderButton')}
            </Button>
          </>
        }
      >
        <Form id="add-forwarder-form" className="ds-form" onSubmit={e => { void handleCreateForwarder(e) }}>
          <Field
            label={t('xpanelEmail.forwarders.sourceAddress')}
            required
            hint={t('xpanelEmail.forwarders.mustUseOneHostedDomains')}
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

          <Field label={t('xpanelEmail.forwarders.action')}>
            {({ id }) => (
              <Select
                id={id}
                value={fwdAction}
                onValueChange={v => setFwdAction(v === 'reject' ? 'reject' : 'forward')}
                options={[
                  { value: 'forward', label: t('xpanelEmail.forwarders.forwardDestinationAddresses') },
                  { value: 'reject', label: t('xpanelEmail.forwarders.rejectSmtpError') },
                ]}
              />
            )}
          </Field>

          {fwdAction === 'forward' ? (
            <Field
              label={t('xpanelEmail.forwarders.destinationAddresses')}
              required
              hint={t('xpanelEmail.forwarders.separateMultipleAddressesCommasNew')}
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
              label={t('xpanelEmail.forwarders.rejectionMessage')}
              required
              hint={t('xpanelEmail.forwarders.up200PrintableAsciiCharacters')}
            >
              {({ id }) => (
                <Input
                  id={id}
                  technicalLtr
                  maxLength={200}
                  value={fwdRejectMsg}
                  onChange={e => setFwdRejectMsg(e.target.value)}
                  placeholder={t('xpanelEmail.forwarders.addressNoLongerMonitored')}
                  required
                />
              )}
            </Field>
          )}
          {fwdError && <ErrorState message={fwdError} />}
        </Form>
      </Drawer>

      {/* Add Domain Forwarder Drawer */}
      <Drawer
        open={addDomOpen}
        onOpenChange={setAddDomOpen}
        title={t('xpanelEmail.forwarders.addDomainForwarder')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setAddDomOpen(false)} disabled={domPending}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" form="add-domain-forwarder-form" variant="primary" loading={domPending}>
              {t('xpanelEmail.forwarders.addDomainForwarderButton')}
            </Button>
          </>
        }
      >
        <Form id="add-domain-forwarder-form" className="ds-form" onSubmit={e => { void handleCreateDomainForwarder(e) }}>
          <Field label={t('xpanelEmail.forwarders.sourceDomain')} required>
            {({ id }) => (
              <Select
                id={id}
                value={domSource}
                onValueChange={setDomSource}
                options={domains.map(d => ({ value: d.name, label: d.name }))}
              />
            )}
          </Field>
          <Field label={t('xpanelEmail.forwarders.targetDomain')} required>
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
        </Form>
      </Drawer>

      {/* Edit Default Address Drawer */}
      <Drawer
        open={Boolean(editDefault)}
        onOpenChange={(open) => {
          if (!open) setEditDefault(null)
        }}
        title={t('xpanelEmail.forwarders.defaultAddressPolicy')}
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
        <Form id="default-address-form" className="ds-form" onSubmit={e => { void handleSaveDefaultAddress(e) }}>
          <Field label={t('xpanelEmail.forwarders.behaviorUnroutedAddresses')}>
            {({ id }) => (
              <Select
                id={id}
                value={defaultKind}
                onValueChange={v => setDefaultKind(v as 'reject' | 'forward' | 'discard')}
                options={[
                  { value: 'reject', label: t('xpanelEmail.forwarders.rejectErrorRecommended') },
                  { value: 'forward', label: t('xpanelEmail.forwarders.forwardEmailAddress') },
                  { value: 'discard', label: t('xpanelEmail.forwarders.discardSilently') },
                ]}
              />
            )}
          </Field>

          {defaultKind === 'forward' && (
            <Field label={t('xpanelEmail.forwarders.forwardDestination')} required>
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
        </Form>
      </Drawer>

      {/* Delete Address Forwarder */}
      <ConfirmDialog
        reversible={false}
        open={Boolean(deleteFwd)}
        onOpenChange={(open) => {
          if (!open) setDeleteFwd(null)
        }}
        title={t('xpanelEmail.forwarders.deleteForwarder')}
        description={t('xpanelEmail.forwarders.mailSentAddressNoLonger')}
        targetLabel={deleteFwd?.sourceAddress ?? ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!deleteFwd) return
          await apiDelete(`/api/mail/forwarders/${encodeURIComponent(deleteFwd.id)}`)
          pushToast({ title: t('xpanelEmail.forwarders.forwarderDeleted'), description: deleteFwd.sourceAddress, tone: 'ok' })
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
        title={t('xpanelEmail.forwarders.deleteDomainForwarder')}
        description={t('xpanelEmail.forwarders.unroutedMailDomainNoLonger')}
        targetLabel={deleteDomFwd ? `${deleteDomFwd.sourceDomain} -> ${deleteDomFwd.targetDomain}` : ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!deleteDomFwd) return
          await apiDelete(`/api/mail/domain-forwarders/${encodeURIComponent(deleteDomFwd.id)}`)
          pushToast({ title: t('xpanelEmail.forwarders.domainForwarderDeleted'), tone: 'ok' })
          await loadAll()
        }}
      />
    </EmailPageShell>
  )
}
