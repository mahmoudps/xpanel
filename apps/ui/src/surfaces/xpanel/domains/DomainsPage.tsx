import { Globe, Lock, Pencil, Plus, RefreshCw, ShieldCheck, Trash2 } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { useNavigate } from 'react-router'
import {
  ActionMenu,
  Bdi,
  Button,
  ConfirmDialog,
  DataTable,
  Dialog,
  Drawer,
  ErrorState,
  Field,
  Input,
  LiveReadState,
  PageHeader,
  Select,
  StatStrip,
  StatusBadge,
  Switch,
  TableSkeleton,
  Wizard,
  useToast,
  type DataTableBulkAction,
  type DataTableColumn,
  type StatItem,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPatch, apiPost } from '../../../lib/api-client.ts'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useDomainCopy } from './labels.ts'
import { parseApiError, useDomainHeader } from './shared.tsx'
import type {
  DomainCertificateView,
  DomainItem,
  DomainKind,
  DomainWorkspaceResponse,
  LimitValue,
  WorkspacePageProps,
} from './types.ts'

const DOMAIN_NAME_RE = /^(?=.{1,253}$)[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?)+$/

export function DomainsPage(props: WorkspacePageProps) {
  const { page } = props
  const { t } = useI18n()
  const { locale, copy } = useDomainCopy()
  const { pageTitle, breadcrumbs } = useDomainHeader(props)
  const { pushToast } = useToast()
  const navigate = useNavigate()

  const [workspace, setWorkspace] = useState<DomainWorkspaceResponse | null>(null)
  const [loading, setLoading] = useState(true)
  const [loadError, setLoadError] = useState<string | null>(null)
  const [kindFilter, setKindFilter] = useState<'all' | DomainKind>('all')
  const [togglingHttpsId, setTogglingHttpsId] = useState<string | null>(null)

  // Create Domain Wizard Drawer state
  const [createOpen, setCreateOpen] = useState(false)
  const [createKind, setCreateKind] = useState<'addon' | 'subdomain' | 'alias'>('addon')
  const [createName, setCreateName] = useState('')
  const [createParentId, setCreateParentId] = useState('')
  const [createDocRoot, setCreateDocRoot] = useState('')
  const [createSiteType, setCreateSiteType] = useState<'php' | 'static'>('php')
  const [createAutoDns, setCreateAutoDns] = useState(false)
  const [creating, setCreating] = useState(false)
  const [createError, setCreateError] = useState<string | null>(null)

  // Edit / TLS Inspect Drawer state
  const [activeDomain, setActiveDomain] = useState<DomainItem | null>(null)
  const [editDocRoot, setEditDocRoot] = useState('')
  const [savingDocRoot, setSavingDocRoot] = useState(false)
  const [editError, setEditError] = useState<string | null>(null)
  const [certView, setCertView] = useState<DomainCertificateView | null>(null)
  const [certLoading, setCertLoading] = useState(false)

  // Delete ConfirmDialog state
  const [deleteTarget, setDeleteTarget] = useState<DomainItem | null>(null)

  // Rename Primary Dialog state
  const [renameOpen, setRenameOpen] = useState(false)
  const [renameNewDomain, setRenameNewDomain] = useState('')
  const [renameConfirmCurrent, setRenameConfirmCurrent] = useState('')
  const [renameKeepAlias, setRenameKeepAlias] = useState(false)
  const [renaming, setRenaming] = useState(false)
  const [renameError, setRenameError] = useState<string | null>(null)

  const loadWorkspace = useCallback(async () => {
    setLoading(true)
    setLoadError(null)
    try {
      const data = await apiGet<DomainWorkspaceResponse>('/api/domains')
      setWorkspace(data)
    } catch (err) {
      setLoadError(parseApiError(err, t('states.errorDefaultBody')).message)
    } finally {
      setLoading(false)
    }
  }, [t])

  useEffect(() => {
    void loadWorkspace()
  }, [loadWorkspace])

  const domains = workspace?.domains ?? []
  const primaryDomain = useMemo(() => domains.find(d => d.kind === 'primary') ?? null, [domains])
  const parentCandidates = useMemo(() => domains.filter(d => d.kind !== 'alias'), [domains])

  const removalMap = useMemo(() => {
    const map = new Map<string, { canRemove: boolean; childCount: number; serviceUserCount: number }>()
    for (const item of workspace?.removals ?? []) {
      map.set(item.domainId, item)
    }
    return map
  }, [workspace?.removals])

  const filteredDomains = useMemo(() => {
    if (kindFilter === 'all') return domains
    return domains.filter(d => d.kind === kindFilter)
  }, [domains, kindFilter])

  const kindLabel = useCallback((kind: DomainKind): string => {
    switch (kind) {
      case 'primary':
        return copy.domains.kindPrimary
      case 'addon':
        return copy.domains.kindAddon
      case 'subdomain':
        return copy.domains.kindSubdomain
      case 'alias':
        return copy.domains.kindAlias
    }
  }, [copy.domains])

  const openDomainDrawer = useCallback(async (domain: DomainItem) => {
    setActiveDomain(domain)
    setEditDocRoot(domain.docRoot)
    setEditError(null)
    setCertView(null)
    setCertLoading(true)
    try {
      const view = await apiGet<DomainCertificateView>(`/api/account/domains/${domain.id}/certificate`)
      setCertView(view)
    } catch {
      setCertView(null)
    } finally {
      setCertLoading(false)
    }
  }, [])

  const handleToggleForceHttps = useCallback(async (domain: DomainItem, enabled: boolean) => {
    if (!workspace) return
    setTogglingHttpsId(domain.id)
    try {
      const res = await apiPost<DomainWorkspaceResponse>('/api/domains/force-https', {
        domainIds: [domain.id],
        enabled,
        expectedRevision: workspace.revision,
      })
      if (res.domains && res.revision) {
        setWorkspace(res)
      } else {
        await loadWorkspace()
      }
      pushToast({ title: copy.common.saved, tone: 'ok' })
    } catch (err) {
      const parsed = parseApiError(err, copy.common.saveFailed)
      pushToast({ title: parsed.message, tone: parsed.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setTogglingHttpsId(null)
    }
  }, [workspace, loadWorkspace, pushToast, copy.common.saved, copy.common.saveFailed])

  const handleBulkForceHttps = useCallback(async (rows: readonly DomainItem[], enabled: boolean) => {
    if (!workspace) return
    const eligibleIds = rows.filter(r => r.kind !== 'alias').map(r => r.id)
    if (eligibleIds.length === 0) return
    try {
      const res = await apiPost<DomainWorkspaceResponse>('/api/domains/force-https', {
        domainIds: eligibleIds,
        enabled,
        expectedRevision: workspace.revision,
      })
      if (res.domains && res.revision) {
        setWorkspace(res)
      } else {
        await loadWorkspace()
      }
      pushToast({ title: copy.domains.bulkHttpsDone, tone: 'ok' })
    } catch (err) {
      const parsed = parseApiError(err, copy.common.saveFailed)
      pushToast({ title: parsed.message, tone: parsed.unknownOutcome ? 'warn' : 'bad' })
    }
  }, [workspace, loadWorkspace, pushToast, copy.domains.bulkHttpsDone, copy.common.saveFailed])

  const bulkActions = useMemo<DataTableBulkAction<DomainItem>[]>(() => [
    {
      id: 'https-on',
      label: copy.domains.enableForceHttps,
      onAction: rows => {
        void handleBulkForceHttps(rows, true)
      },
    },
    {
      id: 'https-off',
      label: copy.domains.disableForceHttps,
      onAction: rows => {
        void handleBulkForceHttps(rows, false)
      },
    },
  ], [copy.domains.enableForceHttps, copy.domains.disableForceHttps, handleBulkForceHttps])

  const columns = useMemo<DataTableColumn<DomainItem>[]>(() => [
    {
      id: 'domain',
      header: copy.common.domain,
      sortValue: row => row.name,
      mobileRole: 'primary',
      cell: row => (
        <div className="min-w-0">
          <div className="flex flex-wrap items-center gap-2">
            <span className="font-semibold text-text">
              <Bdi>{row.name}</Bdi>
            </span>
            {row.suspended && <StatusBadge tone="bad" label={copy.common.suspended} />}
          </div>
          <div className="mt-0.5 text-[12px] leading-[18px] text-muted font-mono truncate">
            <Bdi>{row.docRoot}</Bdi>
          </div>
        </div>
      ),
    },
    {
      id: 'kind',
      header: copy.common.type,
      sortValue: row => row.kind,
      mobileRole: 'secondary',
      cell: row => (
        <div className="flex flex-wrap items-center gap-1.5">
          <StatusBadge tone={row.kind === 'primary' ? 'info' : 'neutral'} label={kindLabel(row.kind)} />
          {row.wildcard && <StatusBadge tone="info" label={copy.domains.wildcardBadge} />}
        </div>
      ),
    },
    {
      id: 'runtime',
      header: copy.domains.phpAndRuntime,
      sortValue: row => row.php?.version ?? row.siteType,
      cell: row => (
        <div className="text-[13px] leading-[20px]">
          <span className="font-mono font-medium text-text">
            <Bdi>{row.siteType === 'php' ? `PHP ${row.php?.version ?? '—'}` : row.siteType}</Bdi>
          </span>
          <div className="text-[12px] leading-[18px] text-muted">
            <Bdi>{row.php?.handler ?? '—'}</Bdi>
          </div>
        </div>
      ),
    },
    {
      id: 'ssl',
      header: copy.domains.sslColumn,
      sortValue: row => (row.certificateId ? 1 : 0),
      cell: row => (
        row.certificateId
          ? <StatusBadge tone="ok" label={copy.domains.sslBound} icon={<ShieldCheck className="size-3.5 shrink-0" />} />
          : <StatusBadge tone="neutral" label={copy.domains.sslNone} />
      ),
    },
    {
      id: 'forceHttps',
      header: copy.domains.forceHttps,
      sortValue: row => (row.forceHttps ? 1 : 0),
      mobileRole: 'metric',
      cell: row => (
        <Switch
          label={copy.domains.forceHttps}
          checked={row.forceHttps === true}
          disabled={row.kind === 'alias' || togglingHttpsId === row.id}
          onCheckedChange={checked => {
            void handleToggleForceHttps(row, checked)
          }}
          className="min-w-[140px]"
        />
      ),
    },
    {
      id: 'actions',
      header: copy.common.actions,
      align: 'end',
      mobileRole: 'actions',
      cell: (row) => {
        const removal = removalMap.get(row.id)
        const canDelete = row.kind !== 'primary' && (removal?.canRemove ?? false)
        return (
          <div className="inline-flex items-center justify-end gap-1">
            <ActionMenu
              items={[
                {
                  id: 'edit-root',
                  label: copy.domains.editRootAction,
                  icon: <Pencil className="size-4" />,
                  onSelect: () => {
                    void openDomainDrawer(row)
                  },
                },
                {
                  id: 'inspect-tls',
                  label: copy.domains.inspectTlsAction,
                  icon: <Lock className="size-4" />,
                  onSelect: () => {
                    void openDomainDrawer(row)
                  },
                },
                {
                  id: 'site-settings',
                  label: copy.domains.siteSettingsAction,
                  icon: <Globe className="size-4" />,
                  onSelect: () => {
                    navigate(`/domains/site-settings?domain=${encodeURIComponent(row.id)}`)
                  },
                },
                {
                  id: 'zone-editor',
                  label: copy.domains.zoneEditorAction,
                  icon: <Globe className="size-4" />,
                  onSelect: () => {
                    navigate(`/domains/zone-editor?zone=${encodeURIComponent(row.name)}`)
                  },
                },
                {
                  id: 'delete',
                  label: t('common.delete'),
                  icon: <Trash2 className="size-4" />,
                  destructive: true,
                  disabled: !canDelete,
                  onSelect: () => {
                    if (canDelete) setDeleteTarget(row)
                  },
                },
              ]}
            />
          </div>
        )
      },
    },
  ], [copy, kindLabel, togglingHttpsId, handleToggleForceHttps, removalMap, openDomainDrawer, navigate, t])

  const formatCap = useCallback((used: number, limit: LimitValue): string => {
    const u = formatNumber(used, locale)
    if (limit === 'unlimited') return `${u} / ${copy.common.unlimited}`
    return `${u} / ${formatNumber(limit, locale)}`
  }, [locale, copy.common.unlimited])

  const stats = useMemo<StatItem[]>(() => {
    const addonCount = domains.filter(d => d.kind === 'addon').length
    const subCount = domains.filter(d => d.kind === 'subdomain').length
    const aliasCount = domains.filter(d => d.kind === 'alias').length
    return [
      {
        id: 'primary',
        label: copy.domains.quotaPrimary,
        value: primaryDomain ? <Bdi>{primaryDomain.name}</Bdi> : '—',
      },
      {
        id: 'addons',
        label: copy.domains.quotaAddons,
        value: workspace ? formatCap(addonCount, workspace.limits.addonDomains) : formatNumber(addonCount, locale),
      },
      {
        id: 'subdomains',
        label: copy.domains.quotaSubdomains,
        value: workspace ? formatCap(subCount, workspace.limits.subdomains) : formatNumber(subCount, locale),
      },
      {
        id: 'aliases',
        label: copy.domains.quotaAliases,
        value: workspace ? formatCap(aliasCount, workspace.limits.aliasDomains) : formatNumber(aliasCount, locale),
      },
    ]
  }, [domains, primaryDomain, workspace, formatCap, locale, copy.domains])

  const resetCreateForm = useCallback(() => {
    setCreateKind('addon')
    setCreateName('')
    setCreateParentId(parentCandidates[0]?.id ?? '')
    setCreateDocRoot('')
    setCreateSiteType('php')
    setCreateAutoDns(false)
    setCreateError(null)
  }, [parentCandidates])

  useEffect(() => {
    if (createOpen && !createParentId && parentCandidates[0]) {
      setCreateParentId(parentCandidates[0].id)
    }
  }, [createOpen, createParentId, parentCandidates])

  const preflightKey = `${createKind}|${createName}|${createParentId}|${createDocRoot}|${createSiteType}`
  const runCreatePreflight = useCallback(async () => {
    const normalized = createName.trim().toLowerCase()
    if (!DOMAIN_NAME_RE.test(normalized)) {
      return { ok: false, message: copy.domains.preflightInvalidName }
    }
    if (domains.some(d => d.name.toLowerCase() === normalized)) {
      return { ok: false, message: copy.domains.preflightDuplicate }
    }
    if ((createKind === 'subdomain' || createKind === 'alias') && !createParentId) {
      return { ok: false, message: copy.domains.preflightNeedParent }
    }
    return { ok: true, message: copy.domains.preflightReady }
  }, [createName, createKind, createParentId, domains, copy.domains])

  const handleCreateSubmit = async () => {
    if (!workspace) return
    setCreating(true)
    setCreateError(null)
    try {
      const normalized = createName.trim().toLowerCase()
      const payload: Record<string, unknown> = {
        name: normalized,
        kind: createKind,
        expectedRevision: workspace.revision,
      }
      if (createKind === 'subdomain' || createKind === 'alias') {
        payload.parentId = createParentId
      }
      if (createKind !== 'alias') {
        payload.siteType = createSiteType
        if (createDocRoot.trim()) {
          payload.docRoot = createDocRoot.trim()
        }
      }
      if (createAutoDns) {
        payload.autoDns = true
      }
      const res = await apiPost<DomainWorkspaceResponse>('/api/domains', payload)
      if (res.domains && res.revision) {
        setWorkspace(res)
      } else {
        await loadWorkspace()
      }
      pushToast({ title: copy.common.created, description: normalized, tone: 'ok' })
      setCreateOpen(false)
      resetCreateForm()
    } catch (err) {
      const parsed = parseApiError(err, copy.common.saveFailed)
      setCreateError(parsed.message)
      pushToast({ title: parsed.message, tone: parsed.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setCreating(false)
    }
  }

  const handleSaveDocRoot = async () => {
    if (!activeDomain || !workspace) return
    setSavingDocRoot(true)
    setEditError(null)
    try {
      const res = await apiPatch<DomainWorkspaceResponse>(`/api/domains/${activeDomain.id}`, {
        docRoot: editDocRoot.trim(),
        expectedRevision: workspace.revision,
      })
      if (res.domains && res.revision) {
        setWorkspace(res)
        const updated = res.domains.find(d => d.id === activeDomain.id)
        if (updated) setActiveDomain(updated)
      } else {
        await loadWorkspace()
      }
      pushToast({ title: copy.common.saved, tone: 'ok' })
    } catch (err) {
      const parsed = parseApiError(err, copy.common.saveFailed)
      setEditError(parsed.message)
    } finally {
      setSavingDocRoot(false)
    }
  }

  const handleDeleteDomain = async () => {
    if (!deleteTarget || !workspace) return
    const res = await apiDelete<DomainWorkspaceResponse>(`/api/domains/${deleteTarget.id}`, {
      confirmName: deleteTarget.name,
      expectedRevision: workspace.revision,
    })
    if (res.domains && res.revision) {
      setWorkspace(res)
    } else {
      await loadWorkspace()
    }
    pushToast({ title: copy.common.deleted, description: deleteTarget.name, tone: 'ok' })
  }

  const handleRenamePrimary = async () => {
    if (!primaryDomain) return
    setRenaming(true)
    setRenameError(null)
    try {
      await apiPost('/api/account/domains/rename-primary', {
        newDomain: renameNewDomain.trim().toLowerCase(),
        confirmCurrentDomain: renameConfirmCurrent.trim().toLowerCase(),
        keepOldAsAlias: renameKeepAlias,
      })
      await loadWorkspace()
      pushToast({ title: copy.domains.renameSuccess, tone: 'ok' })
      setRenameOpen(false)
      setRenameNewDomain('')
      setRenameConfirmCurrent('')
      setRenameKeepAlias(false)
    } catch (err) {
      setRenameError(parseApiError(err, copy.common.saveFailed).message)
    } finally {
      setRenaming(false)
    }
  }

  const resolvedCreateDocRoot = useMemo(() => {
    if (createKind === 'alias') {
      return parentCandidates.find(p => p.id === createParentId)?.docRoot ?? '—'
    }
    if (createDocRoot.trim()) return createDocRoot.trim()
    const home = workspace?.context.home ?? '/home/user'
    const name = createName.trim().toLowerCase() || 'example.com'
    return `${home}/domains/${name}/public_html`
  }, [createKind, createParentId, parentCandidates, createDocRoot, workspace?.context.home, createName])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={page.disposition ?? 'verified'} />}
        primaryAction={{
          label: copy.domains.addDomain,
          icon: <Plus className="size-4" />,
          onClick: () => {
            resetCreateForm()
            setCreateOpen(true)
          },
        }}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              void loadWorkspace()
            },
          },
          {
            id: 'rename-primary',
            label: copy.domains.renamePrimary,
            icon: <Pencil className="size-4" />,
            disabled: !primaryDomain,
            onSelect: () => {
              setRenameError(null)
              setRenameOpen(true)
            },
          },
        ]}
      />

      {loadError ? (
        <ErrorState
          message={loadError}
          onRetry={() => {
            void loadWorkspace()
          }}
        />
      ) : loading && !workspace ? (
        <TableSkeleton rows={5} columns={5} />
      ) : (
        <>
          <DataTable
            rows={filteredDomains}
            columns={columns}
            getRowId={row => row.id}
            getRowLabel={row => row.name}
            selectable
            bulkActions={bulkActions}
            searchable
            searchPlaceholder={copy.domains.searchPlaceholder}
            searchMatcher={(row, q) =>
              row.name.toLowerCase().includes(q) || row.docRoot.toLowerCase().includes(q)
            }
            toolbarExtra={
              <div className="flex flex-wrap items-center gap-1.5" role="group" aria-label={copy.common.type}>
                {(['all', 'primary', 'addon', 'subdomain', 'alias'] as const).map(kind => (
                  <Button
                    key={kind}
                    size="sm"
                    variant={kindFilter === kind ? 'primary' : 'secondary'}
                    onClick={() => setKindFilter(kind)}
                  >
                    {kind === 'all' ? copy.domains.filterAll : kindLabel(kind)}
                  </Button>
                ))}
              </div>
            }
            emptyTitle={t('states.emptyDefaultTitle')}
            emptyDescription={copy.common.noDomains}
          />

          <StatStrip items={stats} />
        </>
      )}

      <Drawer
        open={createOpen}
        onOpenChange={setCreateOpen}
        title={copy.domains.wizardTitle}
        description={copy.domains.wizardDesc}
      >
        <div className="space-y-4">
          {createError && <ErrorState message={createError} />}
          <Wizard
            preflightKey={preflightKey}
            onPreflight={runCreatePreflight}
            submitLabel={copy.domains.addDomain}
            submitting={creating}
            onSubmit={handleCreateSubmit}
            summaryItems={[
              { label: copy.domains.dryRunKind, value: kindLabel(createKind) },
              { label: copy.common.domain, value: createName.trim() ? <Bdi>{createName.trim().toLowerCase()}</Bdi> : '—' },
              { label: copy.domains.dryRunDocRoot, value: <Bdi>{resolvedCreateDocRoot}</Bdi> },
              { label: copy.domains.dryRunDns, value: createAutoDns ? copy.common.yes : copy.common.no },
            ]}
            dryRunPlan={[
              `${copy.domains.dryRunKind}: ${kindLabel(createKind)}`,
              `${copy.domains.dryRunDocRoot}: ${resolvedCreateDocRoot}`,
              `${copy.domains.siteTypeLabel}: ${createKind === 'alias' ? copy.domains.aliasInheritedHint : createSiteType}`,
            ]}
            steps={[
              {
                id: 'identity',
                title: copy.domains.stepIdentity,
                validate: () => {
                  const normalized = createName.trim().toLowerCase()
                  if (!DOMAIN_NAME_RE.test(normalized)) {
                    setCreateError(copy.domains.preflightInvalidName)
                    return false
                  }
                  if ((createKind === 'subdomain' || createKind === 'alias') && !createParentId) {
                    setCreateError(copy.domains.preflightNeedParent)
                    return false
                  }
                  setCreateError(null)
                  return true
                },
                content: (
                  <div className="ds-form">
                    <Field label={copy.common.type} required>
                      {({ id }) => (
                        <Select
                          id={id}
                          value={createKind}
                          onValueChange={val => setCreateKind(val as 'addon' | 'subdomain' | 'alias')}
                          options={[
                            { value: 'addon', label: copy.domains.kindAddon },
                            { value: 'subdomain', label: copy.domains.kindSubdomain },
                            { value: 'alias', label: copy.domains.kindAlias },
                          ]}
                        />
                      )}
                    </Field>
                    <Field label={copy.domains.domainNameLabel} required hint={copy.domains.domainNameHint}>
                      {({ id, describedBy }) => (
                        <Input
                          id={id}
                          aria-describedby={describedBy}
                          value={createName}
                          onChange={e => setCreateName(e.target.value)}
                          placeholder={copy.domains.domainNamePlaceholder}
                          technicalLtr
                          autoCapitalize="none"
                          autoCorrect="off"
                          spellCheck={false}
                        />
                      )}
                    </Field>
                    {(createKind === 'subdomain' || createKind === 'alias') && (
                      <Field label={copy.domains.parentDomainLabel} required>
                        {({ id }) => (
                          <Select
                            id={id}
                            value={createParentId}
                            onValueChange={setCreateParentId}
                            options={parentCandidates.map(d => ({ value: d.id, label: d.name }))}
                          />
                        )}
                      </Field>
                    )}
                  </div>
                ),
              },
              {
                id: 'runtime',
                title: copy.domains.stepRuntime,
                content: (
                  <div className="ds-form">
                    {createKind === 'alias' ? (
                      <p className="m-0 text-[14px] leading-[22px] text-text-2">
                        {copy.domains.aliasInheritedHint}
                      </p>
                    ) : (
                      <>
                        <Field label={copy.domains.siteTypeLabel}>
                          {({ id }) => (
                            <Select
                              id={id}
                              value={createSiteType}
                              onValueChange={val => setCreateSiteType(val as 'php' | 'static')}
                              options={[
                                { value: 'php', label: copy.domains.siteTypePhp },
                                { value: 'static', label: copy.domains.siteTypeStatic },
                              ]}
                            />
                          )}
                        </Field>
                        <Field label={copy.common.docRoot} hint={copy.domains.docRootHint}>
                          {({ id, describedBy }) => (
                            <Input
                              id={id}
                              aria-describedby={describedBy}
                              value={createDocRoot}
                              onChange={e => setCreateDocRoot(e.target.value)}
                              placeholder={resolvedCreateDocRoot}
                              technicalLtr
                            />
                          )}
                        </Field>
                      </>
                    )}
                    <Switch
                      label={copy.domains.autoDnsLabel}
                      description={copy.domains.autoDnsDesc}
                      checked={createAutoDns}
                      onCheckedChange={setCreateAutoDns}
                    />
                  </div>
                ),
              },
              {
                id: 'review',
                title: copy.domains.stepReview,
                content: (
                  <p className="m-0 text-[14px] leading-[22px] text-text-2">
                    {copy.domains.wizardDesc}
                  </p>
                ),
              },
            ]}
          />
        </div>
      </Drawer>

      <Drawer
        open={Boolean(activeDomain)}
        onOpenChange={(open) => {
          if (!open) setActiveDomain(null)
        }}
        title={activeDomain ? activeDomain.name : copy.domains.drawerEditTitle}
        description={activeDomain ? kindLabel(activeDomain.kind) : undefined}
        footer={
          activeDomain && activeDomain.kind !== 'alias' ? (
            <>
              <Button variant="secondary" onClick={() => setActiveDomain(null)}>
                {t('common.close')}
              </Button>
              <Button
                variant="primary"
                loading={savingDocRoot}
                onClick={() => {
                  void handleSaveDocRoot()
                }}
              >
                {copy.domains.saveDocRoot}
              </Button>
            </>
          ) : (
            <Button variant="secondary" onClick={() => setActiveDomain(null)}>
              {t('common.close')}
            </Button>
          )
        }
      >
        {activeDomain && (
          <div className="space-y-6">
            {editError && <ErrorState message={editError} />}

            <div className="ds-form">
              <Field label={copy.common.docRoot}>
                {({ id }) => (
                  <Input
                    id={id}
                    value={editDocRoot}
                    onChange={e => setEditDocRoot(e.target.value)}
                    disabled={activeDomain.kind === 'alias' || savingDocRoot}
                    technicalLtr
                  />
                )}
              </Field>
            </div>

            <div className="rounded-card border border-line bg-subtle p-4 space-y-3">
              <div className="flex items-center justify-between gap-2">
                <h3 className="m-0 text-[16px] leading-[24px] font-semibold text-text">
                  {copy.domains.tlsStatusTitle}
                </h3>
                {certLoading ? (
                  <StatusBadge tone="info" label={t('common.loading')} />
                ) : certView?.covered ? (
                  <StatusBadge tone="ok" label={copy.domains.tlsCovered} />
                ) : (
                  <StatusBadge tone="neutral" label={copy.domains.tlsUncovered} />
                )}
              </div>

              {certView?.certificate && (
                <dl className="m-0 space-y-2 text-[13px] leading-[20px]">
                  <div className="flex items-center justify-between gap-4">
                    <dt className="text-muted">{copy.domains.tlsIssuer}</dt>
                    <dd className="m-0 font-medium text-text">{certView.certificate.issuer ?? '—'}</dd>
                  </div>
                  <div className="flex items-center justify-between gap-4">
                    <dt className="text-muted">{copy.domains.tlsExpires}</dt>
                    <dd className="m-0 font-mono text-text" data-ds-ts="true">
                      <Bdi>{formatDateTime(certView.certificate.notAfter, locale)}</Bdi>
                    </dd>
                  </div>
                </dl>
              )}
            </div>
          </div>
        )}
      </Drawer>

      <ConfirmDialog
        open={Boolean(deleteTarget)}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        title={copy.domains.deleteTitle}
        description={copy.domains.deleteDesc}
        targetLabel={deleteTarget?.name}
        requireTypedTarget
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={handleDeleteDomain}
      />

      <Dialog
        open={renameOpen}
        onOpenChange={setRenameOpen}
        title={copy.domains.renamePrimary}
        description={copy.domains.renamePrimaryDesc}
        footer={
          <>
            <Button variant="secondary" onClick={() => setRenameOpen(false)} disabled={renaming}>
              {t('common.cancel')}
            </Button>
            <Button
              variant="primary"
              loading={renaming}
              disabled={!renameNewDomain.trim() || !renameConfirmCurrent.trim()}
              onClick={() => {
                void handleRenamePrimary()
              }}
            >
              {copy.domains.renameAction}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          {renameError && <ErrorState message={renameError} />}
          <Field label={copy.domains.currentPrimary}>
            {({ id }) => (
              <Input id={id} value={primaryDomain?.name ?? ''} disabled technicalLtr />
            )}
          </Field>
          <Field label={copy.domains.newPrimary} required>
            {({ id }) => (
              <Input
                id={id}
                value={renameNewDomain}
                onChange={e => setRenameNewDomain(e.target.value)}
                placeholder="new-domain.com"
                technicalLtr
              />
            )}
          </Field>
          <Field label={copy.common.confirmTypeName} required>
            {({ id }) => (
              <Input
                id={id}
                value={renameConfirmCurrent}
                onChange={e => setRenameConfirmCurrent(e.target.value)}
                placeholder={primaryDomain?.name ?? ''}
                technicalLtr
              />
            )}
          </Field>
          <Switch
            label={copy.domains.keepOldAlias}
            checked={renameKeepAlias}
            onCheckedChange={setRenameKeepAlias}
          />
        </div>
      </Dialog>
    </div>
  )
}
