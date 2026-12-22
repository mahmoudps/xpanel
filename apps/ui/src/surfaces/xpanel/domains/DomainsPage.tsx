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
import { useAuth } from '../../../lib/auth-context.tsx'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { FolderPathField, withoutHome } from '../files/FolderPathField.tsx'
import { parseApiError, useDomainHeader } from './shared.tsx'
import type {
  DomainCertificateView,
  DomainItem,
  DomainKind,
  DomainWorkspaceResponse,
  LimitValue,
  WorkspacePageProps,
} from './types.ts'
import './messages.ts'

const DOMAIN_NAME_RE = /^(?=.{1,253}$)[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?)+$/

export function DomainsPage(props: WorkspacePageProps) {
  const { page } = props
  const { locale, t } = useI18n()
  const { me } = useAuth()
  const canCreate = !me?.disabledFeatures?.includes('create-domain')
  const canForceHttps = !me?.disabledFeatures?.includes('force-https-redirect')
  const { pageTitle, breadcrumbs } = useDomainHeader(props)
  const { pushToast } = useToast()
  const navigate = useNavigate()

  const {
    data: workspace,
    loading,
    error: workspaceError,
    reload: loadWorkspace,
  } = useLiveResource((signal) => apiGet<DomainWorkspaceResponse>('/api/domains', { signal }))
  const loadError = workspaceError ? parseApiError(workspaceError, t('states.errorDefaultBody')).message : null
  const [kindFilter, setKindFilter] = useState<'all' | DomainKind>('all')
  const [togglingHttpsId, setTogglingHttpsId] = useState<string | null>(null)

  // Create Domain Wizard Drawer state
  const [createOpen, setCreateOpen] = useState(false)
  const [createKind, setCreateKind] = useState<'addon' | 'subdomain' | 'alias'>('addon')
  const [createName, setCreateName] = useState('')
  const [createParentId, setCreateParentId] = useState('')
  // `null` until edited: the field then shows the folder the server creates by default.
  const [createDocRoot, setCreateDocRoot] = useState<string | null>(null)
  const [createSiteType, setCreateSiteType] = useState<'php' | 'static'>('php')
  const [createAutoDns, setCreateAutoDns] = useState(false)
  const [creating, setCreating] = useState(false)
  const [createError, setCreateError] = useState<string | null>(null)
  const [createRevision, setCreateRevision] = useState('')

  // Edit / TLS Inspect Drawer state
  const [activeDomain, setActiveDomain] = useState<DomainItem | null>(null)
  const [editDocRoot, setEditDocRoot] = useState('')
  const [savingDocRoot, setSavingDocRoot] = useState(false)
  const [editError, setEditError] = useState<string | null>(null)
  const [docRootRevision, setDocRootRevision] = useState('')
  const [certView, setCertView] = useState<DomainCertificateView | null>(null)
  const [certLoading, setCertLoading] = useState(false)

  // Delete ConfirmDialog state
  const [deleteTarget, setDeleteTarget] = useState<DomainItem | null>(null)

  // Rename Primary Dialog state
  const [renameOpen, setRenameOpen] = useState(false)
  const [renameNewDomain, setRenameNewDomain] = useState('')
  const [renameKeepAlias, setRenameKeepAlias] = useState(false)
  const [renaming, setRenaming] = useState(false)
  const [renameError, setRenameError] = useState<string | null>(null)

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
        return t('xpanelDomains.domains.kindPrimary')
      case 'addon':
        return t('xpanelDomains.domains.kindAddon')
      case 'subdomain':
        return t('xpanelDomains.domains.kindSubdomain')
      case 'alias':
        return t('xpanelDomains.domains.kindAlias')
    }
  }, [t])

  const openDomainDrawer = useCallback(async (domain: DomainItem) => {
    setActiveDomain(domain)
    setEditDocRoot(withoutHome(domain.docRoot, workspace?.context.home ?? ''))
    setEditError(null)
    setDocRootRevision(workspace?.revision ?? '')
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
  }, [workspace?.revision, workspace?.context.home])

  const handleToggleForceHttps = useCallback(async (domain: DomainItem, enabled: boolean) => {
    if (!workspace) return
    setTogglingHttpsId(domain.id)
    try {
      await apiPost<DomainWorkspaceResponse>('/api/domains/force-https', {
        domainIds: [domain.id],
        enabled,
        expectedRevision: workspace.revision,
      })
      await loadWorkspace()
      pushToast({ title: t('xpanelDomains.common.saved'), tone: 'ok' })
    } catch (err) {
      const parsed = parseApiError(err, t('xpanelDomains.common.saveFailed'))
      pushToast({ title: parsed.message, tone: parsed.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setTogglingHttpsId(null)
    }
  }, [workspace, loadWorkspace, pushToast, t])

  const handleBulkForceHttps = useCallback(async (rows: readonly DomainItem[], enabled: boolean) => {
    if (!workspace) return
    const eligibleIds = rows.filter(r => r.kind !== 'alias').map(r => r.id)
    if (eligibleIds.length === 0) return
    try {
      await apiPost<DomainWorkspaceResponse>('/api/domains/force-https', {
        domainIds: eligibleIds,
        enabled,
        expectedRevision: workspace.revision,
      })
      await loadWorkspace()
      pushToast({ title: t('xpanelDomains.domains.bulkHttpsDone'), tone: 'ok' })
    } catch (err) {
      const parsed = parseApiError(err, t('xpanelDomains.common.saveFailed'))
      pushToast({ title: parsed.message, tone: parsed.unknownOutcome ? 'warn' : 'bad' })
    }
  }, [workspace, loadWorkspace, pushToast, t])

  const bulkActions = useMemo<DataTableBulkAction<DomainItem>[]>(() => [
    {
      id: 'https-on',
      label: t('xpanelDomains.domains.enableForceHttps'),
      onAction: rows => {
        void handleBulkForceHttps(rows, true)
      },
    },
    {
      id: 'https-off',
      label: t('xpanelDomains.domains.disableForceHttps'),
      onAction: rows => {
        void handleBulkForceHttps(rows, false)
      },
    },
  ], [t, handleBulkForceHttps])

  const columns = useMemo<DataTableColumn<DomainItem>[]>(() => [
    {
      id: 'domain',
      header: t('xpanelDomains.common.domain'),
      sortValue: row => row.name,
      mobileRole: 'primary',
      cell: row => (
        <div className="min-w-0">
          <div className="flex flex-wrap items-center gap-2">
            <span className="font-semibold text-text">
              <Bdi>{row.name}</Bdi>
            </span>
            {row.suspended && <StatusBadge tone="bad" label={t('xpanelDomains.common.suspended')} />}
          </div>
          <div className="mt-0.5 text-[12px] leading-[18px] text-muted font-mono truncate">
            <Bdi>{row.docRoot}</Bdi>
          </div>
        </div>
      ),
    },
    {
      id: 'kind',
      header: t('xpanelDomains.common.type'),
      sortValue: row => row.kind,
      mobileRole: 'secondary',
      cell: row => (
        <div className="flex flex-wrap items-center gap-1.5">
          <StatusBadge tone={row.kind === 'primary' ? 'info' : 'neutral'} label={kindLabel(row.kind)} />
          {row.wildcard && <StatusBadge tone="info" label={t('xpanelDomains.domains.wildcardBadge')} />}
        </div>
      ),
    },
    {
      id: 'runtime',
      header: t('xpanelDomains.domains.phpAndRuntime'),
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
      header: t('xpanelDomains.domains.sslColumn'),
      sortValue: row => (row.certificateId ? 1 : 0),
      cell: row => (
        row.certificateId
          ? <StatusBadge tone="ok" label={t('xpanelDomains.domains.sslBound')} icon={<ShieldCheck className="size-3.5 shrink-0" />} />
          : <StatusBadge tone="neutral" label={t('xpanelDomains.domains.sslNone')} />
      ),
    },
    {
      id: 'forceHttps',
      header: t('xpanelDomains.domains.forceHttps'),
      sortValue: row => (row.forceHttps ? 1 : 0),
      mobileRole: 'metric',
      cell: row => (
        <Switch
          label={t('xpanelDomains.domains.forceHttps')}
          checked={row.forceHttps === true}
          disabled={!canForceHttps || row.kind === 'alias' || togglingHttpsId === row.id}
          onCheckedChange={checked => {
            void handleToggleForceHttps(row, checked)
          }}
          className="min-w-[140px]"
        />
      ),
    },
    {
      id: 'actions',
      header: t('xpanelDomains.common.actions'),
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
                  label: t('xpanelDomains.domains.editRootAction'),
                  icon: <Pencil className="size-4" />,
                  onSelect: () => {
                    void openDomainDrawer(row)
                  },
                },
                {
                  id: 'inspect-tls',
                  label: t('xpanelDomains.domains.inspectTlsAction'),
                  icon: <Lock className="size-4" />,
                  onSelect: () => {
                    void openDomainDrawer(row)
                  },
                },
                {
                  id: 'site-settings',
                  label: t('xpanelDomains.domains.siteSettingsAction'),
                  icon: <Globe className="size-4" />,
                  onSelect: () => {
                    navigate(`/domains/site-settings?domain=${encodeURIComponent(row.id)}`)
                  },
                },
                {
                  id: 'zone-editor',
                  label: t('xpanelDomains.domains.zoneEditorAction'),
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
  ], [t, kindLabel, canForceHttps, togglingHttpsId, handleToggleForceHttps, removalMap, openDomainDrawer, navigate])

  const formatCap = useCallback((used: number, limit: LimitValue): string => {
    const u = formatNumber(used, locale)
    if (limit === 'unlimited') return `${u} / ${t('xpanelDomains.common.unlimited')}`
    return `${u} / ${formatNumber(limit, locale)}`
  }, [locale, t])

  const stats = useMemo<StatItem[]>(() => {
    const addonCount = domains.filter(d => d.kind === 'addon').length
    const subCount = domains.filter(d => d.kind === 'subdomain').length
    const aliasCount = domains.filter(d => d.kind === 'alias').length
    return [
      {
        id: 'primary',
        label: t('xpanelDomains.domains.quotaPrimary'),
        value: primaryDomain ? <Bdi>{primaryDomain.name}</Bdi> : '—',
      },
      {
        id: 'addons',
        label: t('xpanelDomains.domains.quotaAddons'),
        value: workspace ? formatCap(addonCount, workspace.limits.addonDomains) : formatNumber(addonCount, locale),
      },
      {
        id: 'subdomains',
        label: t('xpanelDomains.domains.quotaSubdomains'),
        value: workspace ? formatCap(subCount, workspace.limits.subdomains) : formatNumber(subCount, locale),
      },
      {
        id: 'aliases',
        label: t('xpanelDomains.domains.quotaAliases'),
        value: workspace ? formatCap(aliasCount, workspace.limits.aliasDomains) : formatNumber(aliasCount, locale),
      },
    ]
  }, [domains, primaryDomain, workspace, formatCap, locale, t])

  const resetCreateForm = useCallback(() => {
    setCreateKind('addon')
    setCreateName('')
    setCreateParentId(parentCandidates[0]?.id ?? '')
    setCreateDocRoot(null)
    setCreateSiteType('php')
    setCreateAutoDns(false)
    setCreateError(null)
  }, [parentCandidates])

  useEffect(() => {
    if (createOpen && !createParentId && parentCandidates[0]) {
      setCreateParentId(parentCandidates[0].id)
    }
  }, [createOpen, createParentId, parentCandidates])

  const createDocRootValue = createDocRoot ?? createName.trim().toLowerCase()
  const preflightKey = `${createKind}|${createName}|${createParentId}|${createDocRootValue}|${createSiteType}`
  const runCreatePreflight = useCallback(async () => {
    const normalized = createName.trim().toLowerCase()
    if (!DOMAIN_NAME_RE.test(normalized)) {
      return { ok: false, message: t('xpanelDomains.domains.preflightInvalidName') }
    }
    if (domains.some(d => d.name.toLowerCase() === normalized)) {
      return { ok: false, message: t('xpanelDomains.domains.preflightDuplicate') }
    }
    if ((createKind === 'subdomain' || createKind === 'alias') && !createParentId) {
      return { ok: false, message: t('xpanelDomains.domains.preflightNeedParent') }
    }
    return { ok: true, message: t('xpanelDomains.domains.preflightReady') }
  }, [createName, createKind, createParentId, domains, t])

  const handleCreateSubmit = async () => {
    if (!workspace) return
    setCreating(true)
    setCreateError(null)
    try {
      const normalized = createName.trim().toLowerCase()
      const payload: Record<string, unknown> = {
        name: normalized,
        kind: createKind,
        expectedRevision: createRevision,
      }
      if (createKind === 'subdomain' || createKind === 'alias') {
        payload.parentId = createParentId
      }
      if (createKind !== 'alias') {
        payload.siteType = createSiteType
        if (createDocRoot?.trim()) {
          payload.docRoot = createDocRoot.trim()
        }
      }
      if (createAutoDns) {
        payload.autoDns = true
      }
      await apiPost<DomainWorkspaceResponse>('/api/domains', payload)
      await loadWorkspace()
      pushToast({ title: t('xpanelDomains.common.created'), description: normalized, tone: 'ok' })
      setCreateOpen(false)
      resetCreateForm()
    } catch (err) {
      const parsed = parseApiError(err, t('xpanelDomains.common.saveFailed'))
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
        expectedRevision: docRootRevision,
      })
      const updated = res.domains?.find(d => d.id === activeDomain.id)
      if (updated) setActiveDomain(updated)
      if (res.revision) setDocRootRevision(res.revision)
      await loadWorkspace()
      pushToast({ title: t('xpanelDomains.common.saved'), tone: 'ok' })
    } catch (err) {
      const parsed = parseApiError(err, t('xpanelDomains.common.saveFailed'))
      setEditError(parsed.message)
    } finally {
      setSavingDocRoot(false)
    }
  }

  const handleDeleteDomain = async () => {
    if (!deleteTarget || !workspace) return
    await apiDelete<DomainWorkspaceResponse>(`/api/domains/${deleteTarget.id}`, {
      expectedRevision: workspace.revision,
    })
    await loadWorkspace()
    pushToast({ title: t('xpanelDomains.common.deleted'), description: deleteTarget.name, tone: 'ok' })
  }

  const handleRenamePrimary = async () => {
    if (!primaryDomain) return
    setRenaming(true)
    setRenameError(null)
    try {
      await apiPost('/api/account/domains/rename-primary', {
        newDomain: renameNewDomain.trim().toLowerCase(),
        currentDomain: primaryDomain.name,
        keepOldAsAlias: renameKeepAlias,
      })
      await loadWorkspace()
      pushToast({ title: t('xpanelDomains.domains.renameSuccess'), tone: 'ok' })
      setRenameOpen(false)
      setRenameNewDomain('')
      setRenameKeepAlias(false)
    } catch (err) {
      setRenameError(parseApiError(err, t('xpanelDomains.common.saveFailed')).message)
    } finally {
      setRenaming(false)
    }
  }

  const resolvedCreateDocRoot = useMemo(() => {
    if (createKind === 'alias') {
      return parentCandidates.find(p => p.id === createParentId)?.docRoot ?? '—'
    }
    // Left blank, the server uses the folder named after the domain in the home.
    const root = createDocRootValue.trim() || createName.trim().toLowerCase() || 'example.com'
    return root.startsWith('/') ? root : `${workspace?.context.home ?? '/home/user'}/${root}`
  }, [createKind, createParentId, parentCandidates, createDocRootValue, workspace?.context.home, createName])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={page.disposition ?? 'verified'} />}
        primaryAction={canCreate ? {
          label: t('xpanelDomains.domains.addDomain'),
          icon: <Plus className="size-4" />,
          onClick: () => {
            resetCreateForm()
            setCreateRevision(workspace?.revision ?? '')
            setCreateOpen(true)
          },
        } : undefined}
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
            label: t('xpanelDomains.domains.renamePrimary'),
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
          onRetry={loadWorkspace}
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
            bulkActions={canForceHttps ? bulkActions : undefined}
            searchable
            searchPlaceholder={t('xpanelDomains.domains.searchPlaceholder')}
            searchMatcher={(row, q) =>
              row.name.toLowerCase().includes(q) || row.docRoot.toLowerCase().includes(q)
            }
            toolbarExtra={
              <div className="flex flex-wrap items-center gap-1.5" role="group" aria-label={t('xpanelDomains.common.type')}>
                {(['all', 'primary', 'addon', 'subdomain', 'alias'] as const).map(kind => (
                  <Button
                    key={kind}
                    size="sm"
                    variant={kindFilter === kind ? 'primary' : 'secondary'}
                    onClick={() => setKindFilter(kind)}
                  >
                    {kind === 'all' ? t('xpanelDomains.domains.filterAll') : kindLabel(kind)}
                  </Button>
                ))}
              </div>
            }
            emptyTitle={t('states.emptyDefaultTitle')}
            emptyDescription={t('xpanelDomains.common.noDomains')}
          />

          <StatStrip items={stats} />
        </>
      )}

      <Drawer
        open={createOpen}
        onOpenChange={setCreateOpen}
        title={t('xpanelDomains.domains.wizardTitle')}
        description={t('xpanelDomains.domains.wizardDesc')}
      >
        <div className="space-y-4">
          {createError && <ErrorState message={createError} />}
          <Wizard
            preflightKey={preflightKey}
            onPreflight={runCreatePreflight}
            submitLabel={t('xpanelDomains.domains.addDomain')}
            submitting={creating}
            onSubmit={handleCreateSubmit}
            summaryItems={[
              { label: t('xpanelDomains.domains.dryRunKind'), value: kindLabel(createKind) },
              { label: t('xpanelDomains.common.domain'), value: createName.trim() ? <Bdi>{createName.trim().toLowerCase()}</Bdi> : '—' },
              { label: t('xpanelDomains.domains.dryRunDocRoot'), value: <Bdi>{resolvedCreateDocRoot}</Bdi> },
              { label: t('xpanelDomains.domains.dryRunDns'), value: createAutoDns ? t('xpanelDomains.common.yes') : t('xpanelDomains.common.no') },
            ]}
            dryRunPlan={[
              `${t('xpanelDomains.domains.dryRunKind')}: ${kindLabel(createKind)}`,
              `${t('xpanelDomains.domains.dryRunDocRoot')}: ${resolvedCreateDocRoot}`,
              `${t('xpanelDomains.domains.siteTypeLabel')}: ${createKind === 'alias' ? t('xpanelDomains.domains.aliasInheritedHint') : createSiteType}`,
            ]}
            steps={[
              {
                id: 'identity',
                title: t('xpanelDomains.domains.stepIdentity'),
                validate: () => {
                  const normalized = createName.trim().toLowerCase()
                  if (!DOMAIN_NAME_RE.test(normalized)) {
                    setCreateError(t('xpanelDomains.domains.preflightInvalidName'))
                    return false
                  }
                  if ((createKind === 'subdomain' || createKind === 'alias') && !createParentId) {
                    setCreateError(t('xpanelDomains.domains.preflightNeedParent'))
                    return false
                  }
                  setCreateError(null)
                  return true
                },
                content: (
                  <div className="ds-form">
                    <Field label={t('xpanelDomains.common.type')} required>
                      {({ id }) => (
                        <Select
                          id={id}
                          value={createKind}
                          onValueChange={val => setCreateKind(val as 'addon' | 'subdomain' | 'alias')}
                          options={[
                            { value: 'addon', label: t('xpanelDomains.domains.kindAddon') },
                            { value: 'subdomain', label: t('xpanelDomains.domains.kindSubdomain') },
                            { value: 'alias', label: t('xpanelDomains.domains.kindAlias') },
                          ]}
                        />
                      )}
                    </Field>
                    <Field label={t('xpanelDomains.domains.domainNameLabel')} required hint={t('xpanelDomains.domains.domainNameHint')}>
                      {({ id, describedBy }) => (
                        <Input
                          id={id}
                          aria-describedby={describedBy}
                          value={createName}
                          onChange={e => setCreateName(e.target.value)}
                          placeholder={t('xpanelDomains.domains.domainNamePlaceholder')}
                          technicalLtr
                          autoCapitalize="none"
                          autoCorrect="off"
                          spellCheck={false}
                        />
                      )}
                    </Field>
                    {(createKind === 'subdomain' || createKind === 'alias') && (
                      <Field label={t('xpanelDomains.domains.parentDomainLabel')} required>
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
                title: t('xpanelDomains.domains.stepRuntime'),
                content: (
                  <div className="ds-form">
                    {createKind === 'alias' ? (
                      <p className="text-[14px] leading-[22px] text-text-2">
                        {t('xpanelDomains.domains.aliasInheritedHint')}
                      </p>
                    ) : (
                      <>
                        <Field label={t('xpanelDomains.domains.siteTypeLabel')}>
                          {({ id }) => (
                            <Select
                              id={id}
                              value={createSiteType}
                              onValueChange={val => setCreateSiteType(val as 'php' | 'static')}
                              options={[
                                { value: 'php', label: t('xpanelDomains.domains.siteTypePhp') },
                                { value: 'static', label: t('xpanelDomains.domains.siteTypeStatic') },
                              ]}
                            />
                          )}
                        </Field>
                        <FolderPathField
                          label={t('xpanelDomains.common.docRoot')}
                          hint={t('xpanelDomains.domains.docRootHint')}
                          expect="any"
                          value={createDocRootValue}
                          onChange={setCreateDocRoot}
                          home={workspace?.context.home}
                          placeholder={createName.trim().toLowerCase() || 'example.com'}
                        />
                      </>
                    )}
                    <Switch
                      label={t('xpanelDomains.domains.autoDnsLabel')}
                      description={t('xpanelDomains.domains.autoDnsDesc')}
                      checked={createAutoDns}
                      onCheckedChange={setCreateAutoDns}
                    />
                  </div>
                ),
              },
              {
                id: 'review',
                title: t('xpanelDomains.domains.stepReview'),
                content: (
                  <p className="text-[14px] leading-[22px] text-text-2">
                    {t('xpanelDomains.domains.wizardDesc')}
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
        title={activeDomain ? activeDomain.name : t('xpanelDomains.domains.drawerEditTitle')}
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
                {t('xpanelDomains.domains.saveDocRoot')}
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
              <FolderPathField
                label={t('xpanelDomains.common.docRoot')}
                expect="any"
                value={editDocRoot}
                onChange={setEditDocRoot}
                home={workspace?.context.home}
                disabled={activeDomain.kind === 'alias' || savingDocRoot}
              />
            </div>

            <div className="rounded-card border border-line bg-subtle p-4 space-y-3">
              <div className="flex items-center justify-between gap-2">
                <h3 className="text-[16px] leading-[24px] font-semibold text-text">
                  {t('xpanelDomains.domains.tlsStatusTitle')}
                </h3>
                {certLoading ? (
                  <StatusBadge tone="info" label={t('common.loading')} />
                ) : certView?.certificate ? (
                  <StatusBadge tone="ok" label={t('xpanelDomains.domains.tlsCovered')} />
                ) : (
                  <StatusBadge tone="neutral" label={t('xpanelDomains.domains.tlsUncovered')} />
                )}
              </div>

              {certView?.certificate && (
                <dl className="space-y-2 text-[13px] leading-[20px]">
                  <div className="flex items-center justify-between gap-4">
                    <dt className="text-muted">{t('xpanelDomains.domains.tlsSource')}</dt>
                    <dd className="font-medium text-text"><Bdi>{certView.certificate.source.toUpperCase()}</Bdi></dd>
                  </div>
                  <div className="flex items-center justify-between gap-4">
                    <dt className="text-muted">{t('xpanelDomains.domains.tlsExpires')}</dt>
                    <dd className="font-mono text-text" data-ds-ts="true">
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
        reversible={false}
        open={Boolean(deleteTarget)}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        title={t('xpanelDomains.domains.deleteTitle')}
        description={t('xpanelDomains.domains.deleteDesc')}
        targetLabel={deleteTarget?.name ?? ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={handleDeleteDomain}
      />

      <Dialog
        open={renameOpen}
        onOpenChange={setRenameOpen}
        title={t('xpanelDomains.domains.renamePrimary')}
        description={t('xpanelDomains.domains.renamePrimaryDesc')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setRenameOpen(false)} disabled={renaming}>
              {t('common.cancel')}
            </Button>
            <Button
              variant="primary"
              loading={renaming}
              disabled={!renameNewDomain.trim()}
              onClick={() => {
                void handleRenamePrimary()
              }}
            >
              {t('xpanelDomains.domains.renameAction')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          {renameError && <ErrorState message={renameError} />}
          <Field label={t('xpanelDomains.domains.currentPrimary')}>
            {({ id }) => (
              <Input id={id} value={primaryDomain?.name ?? ''} disabled technicalLtr />
            )}
          </Field>
          <Field label={t('xpanelDomains.domains.newPrimary')} required>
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
          <Switch
            label={t('xpanelDomains.domains.keepOldAlias')}
            checked={renameKeepAlias}
            onCheckedChange={setRenameKeepAlias}
          />
        </div>
      </Dialog>
    </div>
  )
}
