import { Pencil, Plus, RefreshCw, Trash2 } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  ConfirmDialog,
  DataTable,
  Drawer,
  ErrorState,
  Field,
  Input,
  LiveReadState,
  PageHeader,
  Select,
  StatusBadge,
  Switch,
  TableSkeleton,
  Tabs,
  useToast,
  type DataTableColumn,
  type TabItem,
} from '../../../components/index.ts'
import { ApiError, apiGet, apiPut } from '../../../lib/api-client.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useDomainCopy } from './labels.ts'
import { parseApiError, useDomainHeader } from './shared.tsx'
import type {
  DomainItem,
  DomainWorkspaceResponse,
  RedirectRuleEntry,
  WebDirectiveRedirectsResponse,
  WorkspacePageProps,
} from './types.ts'

const PATH_RE = /^\/(?:[A-Za-z0-9._~!*+,;=:@-]+(?:\/[A-Za-z0-9._~!*+,;=:@-]+)*\/?)?$/

function isValidHttpUrl(raw: string): boolean {
  try {
    const u = new URL(raw)
    return (u.protocol === 'http:' || u.protocol === 'https:') && !u.username && !u.password
  } catch {
    return false
  }
}

export function RedirectsPage(props: WorkspacePageProps) {
  const { page } = props
  const { t } = useI18n()
  const { locale, copy } = useDomainCopy()
  const { pageTitle, breadcrumbs } = useDomainHeader(props)
  const { pushToast } = useToast()

  const [pickedDomainId, setSelectedDomainId] = useState('')
  const {
    data: workspace,
    loading,
    error: workspaceError,
    reload: loadDomains,
  } = useLiveResource((signal) => apiGet<DomainWorkspaceResponse>('/api/domains', { signal }))
  const loadError = workspaceError ? parseApiError(workspaceError, t('states.errorDefaultBody')).message : null
  const workspaceDomains = workspace?.domains
  const selectedDomainId = useMemo(() => {
    if (!workspaceDomains) return ''
    if (pickedDomainId && workspaceDomains.some(d => d.id === pickedDomainId)) return pickedDomainId
    return workspaceDomains.find(d => d.kind !== 'alias')?.id ?? workspaceDomains[0]?.id ?? ''
  }, [workspaceDomains, pickedDomainId])
  const {
    data: directiveView,
    loading: rulesLoading,
    error: rulesLoadError,
    reload: loadPathRedirects,
  } = useLiveResource(
    (signal) =>
      selectedDomainId
        ? apiGet<WebDirectiveRedirectsResponse>(`/api/domains/${selectedDomainId}/web-directives/redirects`, { signal })
        : Promise.resolve(null),
    { deps: [selectedDomainId] },
  )
  const rulesError = rulesLoadError ? parseApiError(rulesLoadError, t('states.errorDefaultBody')).message : null
  const [activeTab, setActiveTab] = useState('path-rules')

  // Add/Edit path redirect Drawer
  const [ruleDrawerOpen, setRuleDrawerOpen] = useState(false)
  const [editingPath, setEditingPath] = useState<string | null>(null)
  const [ruleStatus, setRuleStatus] = useState<'301' | '302'>('301')
  const [rulePath, setRulePath] = useState('')
  const [ruleTarget, setRuleTarget] = useState('')
  const [ruleFormError, setRuleFormError] = useState<string | null>(null)
  const [ruleRevision, setRuleRevision] = useState('')
  const [savingRule, setSavingRule] = useState(false)

  // Delete path redirect ConfirmDialog
  const [deleteTarget, setDeleteTarget] = useState<RedirectRuleEntry | null>(null)

  // Domain-level redirect Drawer
  const [domainEditTarget, setDomainEditTarget] = useState<DomainItem | null>(null)
  const [domainToUrl, setDomainToUrl] = useState('')
  const [domainCode, setDomainCode] = useState<'301' | '302'>('301')
  const [domainKeepPath, setDomainKeepPath] = useState(true)
  const [domainEditError, setDomainEditError] = useState<string | null>(null)
  const [savingDomainRedirect, setSavingDomainRedirect] = useState(false)

  const nonAliasDomains = useMemo(
    () => (workspace?.domains ?? []).filter(d => d.kind !== 'alias'),
    [workspace?.domains],
  )

  const openAddRuleDrawer = useCallback(() => {
    setEditingPath(null)
    setRuleStatus('301')
    setRulePath('')
    setRuleTarget('')
    setRuleFormError(null)
    setRuleRevision(directiveView?.document.revision ?? '')
    setRuleDrawerOpen(true)
  }, [directiveView?.document.revision])

  const openEditRuleDrawer = useCallback((entry: RedirectRuleEntry) => {
    setEditingPath(entry.path)
    setRuleStatus(String(entry.status) as '301' | '302')
    setRulePath(entry.path)
    setRuleTarget(entry.target)
    setRuleFormError(null)
    setRuleRevision(directiveView?.document.revision ?? '')
    setRuleDrawerOpen(true)
  }, [directiveView?.document.revision])

  const handleSaveRule = async () => {
    if (!directiveView || !selectedDomainId) return
    const pathTrimmed = rulePath.trim()
    const targetTrimmed = ruleTarget.trim()
    if (!PATH_RE.test(pathTrimmed) || pathTrimmed.split('/').some(seg => seg === '.' || seg === '..')) {
      setRuleFormError(copy.redirects.rulePathInvalid)
      return
    }
    if (!isValidHttpUrl(targetTrimmed)) {
      setRuleFormError(copy.redirects.ruleUrlInvalid)
      return
    }

    setSavingRule(true)
    setRuleFormError(null)
    try {
      const nextEntry: RedirectRuleEntry = {
        status: ruleStatus === '302' ? 302 : 301,
        path: pathTrimmed,
        target: targetTrimmed,
      }
      const existing = directiveView.model.entries
      const filtered = existing.filter(item => item.path !== (editingPath ?? pathTrimmed))
      await apiPut<WebDirectiveRedirectsResponse>(
        `/api/domains/${selectedDomainId}/web-directives/redirects`,
        {
          expectedRevision: ruleRevision,
          model: { entries: [...filtered, nextEntry] },
        },
      )
      await loadPathRedirects()
      setRuleDrawerOpen(false)
      pushToast({ title: copy.common.saved, tone: 'ok' })
    } catch (err) {
      const parsed = parseApiError(err, copy.common.saveFailed)
      setRuleFormError(parsed.message)
      pushToast({ title: parsed.message, tone: parsed.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setSavingRule(false)
    }
  }

  const handleDeleteRule = async () => {
    if (!deleteTarget || !directiveView || !selectedDomainId) return
    const nextEntries = directiveView.model.entries.filter(item => item.path !== deleteTarget.path)
    await apiPut<WebDirectiveRedirectsResponse>(
      `/api/domains/${selectedDomainId}/web-directives/redirects`,
      {
        expectedRevision: directiveView.document.revision,
        model: { entries: nextEntries },
      },
    )
    await loadPathRedirects()
    pushToast({ title: copy.common.deleted, description: deleteTarget.path, tone: 'ok' })
  }

  const openDomainRedirectDrawer = useCallback((domain: DomainItem) => {
    setDomainEditTarget(domain)
    setDomainToUrl(domain.redirect?.to ?? '')
    setDomainCode(domain.redirect?.code === 302 ? '302' : '301')
    // A new redirect keeps the path, so deep links and search results land on the same page.
    setDomainKeepPath(domain.redirect?.keepPath ?? true)
    setDomainEditError(null)
  }, [])

  const handleSaveDomainRedirect = async (clear = false) => {
    if (!domainEditTarget) return
    const trimmed = clear ? '' : domainToUrl.trim()
    if (!clear && trimmed && !isValidHttpUrl(trimmed)) {
      setDomainEditError(copy.redirects.ruleUrlInvalid)
      return
    }
    if (!clear && trimmed && domainKeepPath && /[?#%$]/.test(trimmed)) {
      setDomainEditError(copy.redirects.keepPathUrlInvalid)
      return
    }
    setSavingDomainRedirect(true)
    setDomainEditError(null)
    try {
      await apiPut(`/api/account/domains/${domainEditTarget.id}/redirect`, {
        to: trimmed || null,
        ...(trimmed ? { code: domainCode === '302' ? 302 : 301, keepPath: domainKeepPath } : {}),
      })
      await loadDomains()
      setDomainEditTarget(null)
      pushToast({ title: copy.common.saved, tone: 'ok' })
    } catch (err) {
      setDomainEditError(parseApiError(err, copy.common.saveFailed).message)
    } finally {
      setSavingDomainRedirect(false)
    }
  }

  const ruleColumns = useMemo<DataTableColumn<RedirectRuleEntry>[]>(() => [
    {
      id: 'path',
      header: copy.redirects.fromPath,
      sortValue: row => row.path,
      mobileRole: 'primary',
      cell: row => <span className="font-mono font-medium text-text"><Bdi>{row.path}</Bdi></span>,
    },
    {
      id: 'status',
      header: copy.redirects.statusCode,
      sortValue: row => row.status,
      mobileRole: 'metric',
      cell: row => (
        <StatusBadge
          tone={row.status === 301 ? 'info' : 'warn'}
          label={row.status === 301 ? copy.redirects.permanent301 : copy.redirects.temporary302}
        />
      ),
    },
    {
      id: 'target',
      header: copy.redirects.toUrl,
      sortValue: row => row.target,
      mobileRole: 'secondary',
      cell: row => <span className="font-mono text-[13px] text-text-2 break-all"><Bdi>{row.target}</Bdi></span>,
    },
    {
      id: 'actions',
      header: copy.common.actions,
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <div className="inline-flex items-center justify-end gap-1">
          <Button
            variant="ghost"
            size="sm"
            iconOnly
            aria-label={`${t('common.edit')} ${row.path}`}
            disabled={!directiveView?.capabilities.canSave}
            onClick={() => openEditRuleDrawer(row)}
          >
            <Pencil className="size-4" />
          </Button>
          <Button
            variant="ghost"
            size="sm"
            iconOnly
            aria-label={`${t('common.delete')} ${row.path}`}
            disabled={!directiveView?.capabilities.canSave}
            onClick={() => setDeleteTarget(row)}
          >
            <Trash2 className="size-4 text-bad" />
          </Button>
        </div>
      ),
    },
  ], [copy.redirects, copy.common.actions, t, directiveView?.capabilities.canSave, openEditRuleDrawer])

  const domainColumns = useMemo<DataTableColumn<DomainItem>[]>(() => [
    {
      id: 'domain',
      header: copy.common.domain,
      sortValue: row => row.name,
      mobileRole: 'primary',
      cell: row => <span className="font-semibold text-text"><Bdi>{row.name}</Bdi></span>,
    },
    {
      id: 'code',
      header: copy.redirects.statusCode,
      sortValue: row => row.redirect?.code ?? 0,
      mobileRole: 'metric',
      cell: row => (
        row.redirect ? (
          <StatusBadge
            tone={row.redirect.code === 301 ? 'info' : 'warn'}
            label={row.redirect.code === 301 ? copy.redirects.permanent301 : copy.redirects.temporary302}
          />
        ) : (
          <StatusBadge tone="neutral" label={copy.common.none} />
        )
      ),
    },
    {
      id: 'target',
      header: copy.redirects.toUrl,
      sortValue: row => row.redirect?.to ?? '',
      mobileRole: 'secondary',
      cell: row => (
        row.redirect
          ? (
              <span className="flex flex-col gap-1">
                <span className="font-mono text-[13px] text-text-2 break-all"><Bdi>{row.redirect.to}</Bdi></span>
                <span className="text-[12px] text-muted">
                  {row.redirect.keepPath ? copy.redirects.keepsPath : copy.redirects.dropsPath}
                </span>
              </span>
            )
          : row.kind === 'alias'
            ? <span className="text-[13px] text-muted">{copy.redirects.inheritedAlias}</span>
            : <span className="text-muted">—</span>
      ),
    },
    {
      id: 'actions',
      header: copy.common.actions,
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <Button
          variant="secondary"
          size="sm"
          onClick={() => openDomainRedirectDrawer(row)}
        >
          {t('common.edit')}
        </Button>
      ),
    },
  ], [copy, t, openDomainRedirectDrawer])

  const canSaveRules = directiveView?.capabilities.canSave ?? false

  const tabItems = useMemo<TabItem[]>(() => [
    {
      value: 'path-rules',
      label: copy.redirects.tabPathRules,
      content: (
        <div className="space-y-4">
          {rulesError ? (
            <ErrorState
              message={rulesError}
              hostGated={rulesLoadError instanceof ApiError && rulesLoadError.hostGated}
              onRetry={loadPathRedirects}
            />
          ) : rulesLoading && !directiveView ? (
            <TableSkeleton rows={4} columns={4} />
          ) : (
            <DataTable
              rows={directiveView?.model.entries ?? []}
              columns={ruleColumns}
              getRowId={r => r.path}
              getRowLabel={r => r.path}
              searchable
              searchPlaceholder={copy.redirects.searchPlaceholder}
              searchMatcher={(r, q) => r.path.toLowerCase().includes(q) || r.target.toLowerCase().includes(q)}
              toolbarExtra={
                <div className="flex flex-wrap items-center gap-3">
                  <div className="min-w-[200px]">
                    <Select
                      ariaLabel={copy.common.selectDomain}
                      value={selectedDomainId}
                      onValueChange={setSelectedDomainId}
                      options={nonAliasDomains.map(d => ({ value: d.id, label: d.name }))}
                    />
                  </div>
                  {directiveView && directiveView.document.unmanagedLines > 0 && (
                    <StatusBadge
                      tone="neutral"
                      label={`${copy.redirects.unmanagedLinesLabel}: ${formatNumber(directiveView.document.unmanagedLines, locale)}`}
                    />
                  )}
                </div>
              }
              emptyTitle={t('states.emptyDefaultTitle')}
              emptyDescription={t('states.emptyDefaultBody')}
            />
          )}
        </div>
      ),
    },
    {
      value: 'domain-redirects',
      label: copy.redirects.tabDomainRedirects,
      content: (
        <DataTable
          rows={workspace?.domains ?? []}
          columns={domainColumns}
          getRowId={d => d.id}
          getRowLabel={d => d.name}
          searchable
          searchPlaceholder={copy.redirects.searchPlaceholder}
          searchMatcher={(d, q) => d.name.toLowerCase().includes(q) || (d.redirect?.to.toLowerCase().includes(q) ?? false)}
        />
      ),
    },
  ], [
    copy.redirects,
    copy.common.selectDomain,
    rulesError,
    rulesLoadError,
    rulesLoading,
    directiveView,
    ruleColumns,
    selectedDomainId,
    nonAliasDomains,
    locale,
    t,
    workspace?.domains,
    domainColumns,
    loadPathRedirects,
  ])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          <LiveReadState
            state={directiveView && !canSaveRules ? 'host-gated' : (page.disposition ?? 'verified')}
            detail={directiveView && !canSaveRules ? (directiveView.context.engine !== 'apache' ? copy.redirects.engineBlocked : undefined) : undefined}
          />
        }
        primaryAction={{
          label: copy.redirects.addRedirect,
          icon: <Plus className="size-4" />,
          disabled: activeTab === 'path-rules' ? !canSaveRules : nonAliasDomains.length === 0,
          onClick: () => {
            if (activeTab === 'path-rules') {
              openAddRuleDrawer()
            } else if (nonAliasDomains[0]) {
              openDomainRedirectDrawer(nonAliasDomains[0])
            }
          },
        }}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              void loadDomains()
              void loadPathRedirects()
            },
          },
        ]}
      />

      {loadError ? (
        <ErrorState
          message={loadError}
          hostGated={workspaceError instanceof ApiError && workspaceError.hostGated}
          onRetry={loadDomains}
        />
      ) : loading && !workspace ? (
        <TableSkeleton rows={5} columns={4} />
      ) : (
        <Tabs items={tabItems} value={activeTab} onValueChange={setActiveTab} />
      )}

      <Drawer
        open={ruleDrawerOpen}
        onOpenChange={(open) => {
          if (!open && !savingRule) setRuleDrawerOpen(false)
        }}
        title={editingPath ? copy.redirects.editRedirect : copy.redirects.addRedirect}
        footer={
          <>
            <Button variant="secondary" onClick={() => setRuleDrawerOpen(false)} disabled={savingRule}>
              {t('common.cancel')}
            </Button>
            <Button
              variant="primary"
              loading={savingRule}
              onClick={() => {
                void handleSaveRule()
              }}
            >
              {t('common.save')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          {ruleFormError && <ErrorState message={ruleFormError} />}
          <Field label={copy.redirects.statusCode} required>
            {({ id }) => (
              <Select
                id={id}
                value={ruleStatus}
                onValueChange={v => setRuleStatus(v as '301' | '302')}
                options={[
                  { value: '301', label: copy.redirects.permanent301 },
                  { value: '302', label: copy.redirects.temporary302 },
                ]}
              />
            )}
          </Field>
          <Field label={copy.redirects.fromPath} required hint={copy.redirects.fromPathHint}>
            {({ id, describedBy }) => (
              <Input
                id={id}
                aria-describedby={describedBy}
                value={rulePath}
                onChange={e => setRulePath(e.target.value)}
                placeholder="/old-page"
                technicalLtr
              />
            )}
          </Field>
          <Field label={copy.redirects.toUrl} required hint={copy.redirects.toUrlHint}>
            {({ id, describedBy }) => (
              <Input
                id={id}
                type="url"
                aria-describedby={describedBy}
                value={ruleTarget}
                onChange={e => setRuleTarget(e.target.value)}
                placeholder="https://example.com/new-page"
                technicalLtr
              />
            )}
          </Field>
        </div>
      </Drawer>

      <Drawer
        open={Boolean(domainEditTarget)}
        onOpenChange={(open) => {
          if (!open && !savingDomainRedirect) setDomainEditTarget(null)
        }}
        title={domainEditTarget ? domainEditTarget.name : copy.redirects.tabDomainRedirects}
        footer={
          <>
            <Button
              variant="secondary"
              disabled={savingDomainRedirect || !domainEditTarget?.redirect}
              onClick={() => {
                void handleSaveDomainRedirect(true)
              }}
            >
              {copy.redirects.clearRedirect}
            </Button>
            <Button
              variant="primary"
              loading={savingDomainRedirect}
              onClick={() => {
                void handleSaveDomainRedirect(false)
              }}
            >
              {copy.redirects.saveDomainRedirect}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          {domainEditError && <ErrorState message={domainEditError} />}
          <Field label={copy.redirects.statusCode}>
            {({ id }) => (
              <Select
                id={id}
                value={domainCode}
                onValueChange={v => setDomainCode(v as '301' | '302')}
                options={[
                  { value: '301', label: copy.redirects.permanent301 },
                  { value: '302', label: copy.redirects.temporary302 },
                ]}
              />
            )}
          </Field>
          <Field label={copy.redirects.domainTargetLabel} hint={copy.redirects.toUrlHint}>
            {({ id, describedBy }) => (
              <Input
                id={id}
                type="url"
                aria-describedby={describedBy}
                value={domainToUrl}
                onChange={e => setDomainToUrl(e.target.value)}
                placeholder="https://destination.example"
                technicalLtr
              />
            )}
          </Field>
          <Switch
            checked={domainKeepPath}
            onCheckedChange={setDomainKeepPath}
            label={copy.redirects.keepPathLabel}
            description={copy.redirects.keepPathHint}
          />
        </div>
      </Drawer>

      <ConfirmDialog
        reversible={false}
        open={Boolean(deleteTarget)}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        title={copy.redirects.deleteTitle}
        description={copy.redirects.deleteDesc}
        targetLabel={deleteTarget?.path ?? ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={handleDeleteRule}
      />
    </div>
  )
}
