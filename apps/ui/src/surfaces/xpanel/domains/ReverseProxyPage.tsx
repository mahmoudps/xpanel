import { Pencil, Plus, RefreshCw, Trash2 } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import {
  ActionMenu,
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
  type RowAction,
  type TabItem,
} from '../../../components/index.ts'
import { ApiError, apiDelete, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { parseApiError, useDomainHeader } from './shared.tsx'
import type {
  DomainItem,
  DomainWorkspaceResponse,
  ProxyHeaderEntry,
  ProxyProjectItem,
  ProxyProjectsResponse,
  ProxyRuleItem,
  ProxyRulesResponse,
  WorkspacePageProps,
} from './types.ts'
import './messages.ts'

export function ReverseProxyPage(props: WorkspacePageProps) {
  const { page } = props
  const { locale, t } = useI18n()
  const { pageTitle, breadcrumbs } = useDomainHeader(props)
  const { pushToast } = useToast()

  const [activeTab, setActiveTab] = useState('domain-mode')
  const { data, loading, error: dataError, reload: loadAll } = useLiveResource(async (signal) => {
    const [domRes, ruleRes, projRes] = await Promise.all([
      apiGet<DomainWorkspaceResponse>('/api/domains', { signal }),
      apiGet<ProxyRulesResponse>('/api/account/domains/proxy-rules', { signal }),
      apiGet<ProxyProjectsResponse>('/api/account/proxy-projects', { signal }),
    ])
    return { domainWorkspace: domRes, rulesView: ruleRes, projectsView: projRes }
  })
  const domainWorkspace = data?.domainWorkspace ?? null
  const rulesView = data?.rulesView ?? null
  const projectsView = data?.projectsView ?? null
  const loadError = dataError ? parseApiError(dataError, t('states.errorDefaultBody')).message : null

  // Domain mode Drawer
  const [modeTarget, setModeTarget] = useState<DomainItem | null>(null)
  const [modeSiteType, setModeSiteType] = useState<'proxy' | 'php' | 'static'>('proxy')
  const [modeUpstream, setModeUpstream] = useState('')
  const [modeWebsocket, setModeWebsocket] = useState(true)
  const [modeHostHeader, setModeHostHeader] = useState<'client' | 'upstream'>('client')
  const [modeHeaders, setModeHeaders] = useState<ProxyHeaderEntry[]>([])
  const [modeSaving, setModeSaving] = useState(false)
  const [modeError, setModeError] = useState<string | null>(null)
  const [modeRevision, setModeRevision] = useState('')

  // Path rule Drawer
  const [ruleDrawerOpen, setRuleDrawerOpen] = useState(false)
  const [editingRule, setEditingRule] = useState<ProxyRuleItem | null>(null)
  const [ruleDomainId, setRuleDomainId] = useState('')
  const [rulePath, setRulePath] = useState('/api')
  const [ruleTarget, setRuleTarget] = useState('http://127.0.0.1:3000')
  const [ruleWebsocket, setRuleWebsocket] = useState(true)
  const [ruleHostHeader, setRuleHostHeader] = useState<'client' | 'upstream'>('client')
  const [ruleSaving, setRuleSaving] = useState(false)
  const [ruleError, setRuleError] = useState<string | null>(null)
  const [ruleRevision, setRuleRevision] = useState('')
  const [deleteRuleTarget, setDeleteRuleTarget] = useState<ProxyRuleItem | null>(null)

  // Project Drawer
  const [projectDrawerOpen, setProjectDrawerOpen] = useState(false)
  const [editingProject, setEditingProject] = useState<ProxyProjectItem | null>(null)
  const [projectName, setProjectName] = useState('')
  const [projectDomainsText, setProjectDomainsText] = useState('')
  const [projectPath, setProjectPath] = useState('/')
  const [projectTarget, setProjectTarget] = useState('http://127.0.0.1:3000')
  const [projectHostHeader, setProjectHostHeader] = useState<'client' | 'upstream'>('client')
  const [projectWebsocket, setProjectWebsocket] = useState(true)
  const [projectCache, setProjectCache] = useState(true)
  const [projectGzip, setProjectGzip] = useState(true)
  const [projectSsl, setProjectSsl] = useState(false)
  const [projectNote, setProjectNote] = useState('')
  const [projectSaving, setProjectSaving] = useState(false)
  const [projectError, setProjectError] = useState<string | null>(null)
  const [projectRevision, setProjectRevision] = useState('')
  const [deleteProjectTarget, setDeleteProjectTarget] = useState<ProxyProjectItem | null>(null)

  const domains = domainWorkspace?.domains ?? []
  const aliasParentIds = useMemo(
    () => new Set(domains.filter(d => d.kind === 'alias' && d.parentId).map(d => d.parentId!)),
    [domains],
  )

  const openModeDrawer = useCallback((domain: DomainItem) => {
    setModeTarget(domain)
    setModeSiteType(domain.siteType === 'proxy' ? 'proxy' : domain.siteType === 'static' ? 'static' : 'php')
    setModeUpstream(domain.upstream ?? 'http://127.0.0.1:3000')
    setModeWebsocket(domain.proxy?.websocket ?? true)
    setModeHostHeader(domain.proxy?.hostHeader ?? 'client')
    setModeHeaders([...(domain.proxy?.headers ?? [])])
    setModeError(null)
    setModeRevision(domainWorkspace?.revision ?? '')
  }, [domainWorkspace?.revision])

  const handleSaveDomainMode = async () => {
    if (!modeTarget || !domainWorkspace) return
    setModeSaving(true)
    setModeError(null)
    try {
      const payload: Record<string, unknown> = {
        expectedRevision: modeRevision,
        siteType: modeSiteType,
      }
      if (modeSiteType === 'proxy') {
        payload.upstream = modeUpstream.trim()
        payload.proxy = {
          websocket: modeWebsocket,
          hostHeader: modeHostHeader,
          headers: modeHeaders.filter(h => h.name.trim() && h.value.trim()),
        }
      }
      await apiPut<DomainWorkspaceResponse>(`/api/domains/${modeTarget.id}/reverse-proxy`, payload)
      await loadAll()
      setModeTarget(null)
      pushToast({ title: t('xpanelDomains.common.saved'), tone: 'ok' })
    } catch (err) {
      const parsed = parseApiError(err, t('xpanelDomains.common.saveFailed'))
      setModeError(parsed.message)
      pushToast({ title: parsed.message, tone: parsed.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setModeSaving(false)
    }
  }

  const eligibleRuleDomains = useMemo(
    () => (rulesView?.domains ?? []).filter(d => !d.blocked),
    [rulesView?.domains],
  )

  const openAddRuleDrawer = useCallback(() => {
    setEditingRule(null)
    setRuleDomainId(eligibleRuleDomains[0]?.id ?? '')
    setRulePath('/api')
    setRuleTarget('http://127.0.0.1:3000')
    setRuleWebsocket(true)
    setRuleHostHeader('client')
    setRuleError(null)
    setRuleRevision(rulesView?.revision ?? '')
    setRuleDrawerOpen(true)
  }, [eligibleRuleDomains, rulesView?.revision])

  const openEditRuleDrawer = useCallback((rule: ProxyRuleItem) => {
    setEditingRule(rule)
    setRuleDomainId(rule.domainId ?? '')
    setRulePath(rule.path)
    setRuleTarget(rule.target)
    setRuleWebsocket(rule.websocket)
    setRuleHostHeader(rule.hostHeader)
    setRuleError(null)
    setRuleRevision(rulesView?.revision ?? '')
    setRuleDrawerOpen(true)
  }, [rulesView?.revision])

  const handleSaveRule = async () => {
    if (!rulesView) return
    setRuleSaving(true)
    setRuleError(null)
    try {
      if (editingRule) {
        await apiPut<ProxyRulesResponse>(
          `/api/account/domains/proxy-rules/${encodeURIComponent(editingRule.domain)}`,
          {
            expectedRevision: ruleRevision,
            path: rulePath.trim(),
            target: ruleTarget.trim(),
            websocket: ruleWebsocket,
            hostHeader: ruleHostHeader,
            headers: editingRule.headers,
          },
        )
        await loadAll()
      } else {
        await apiPost<ProxyRulesResponse>('/api/account/domains/proxy-rules', {
          expectedRevision: ruleRevision,
          domainId: ruleDomainId,
          path: rulePath.trim(),
          target: ruleTarget.trim(),
          websocket: ruleWebsocket,
          hostHeader: ruleHostHeader,
          headers: [],
        })
        await loadAll()
      }
      setRuleDrawerOpen(false)
      pushToast({ title: t('xpanelDomains.common.saved'), tone: 'ok' })
    } catch (err) {
      const parsed = parseApiError(err, t('xpanelDomains.common.saveFailed'))
      setRuleError(parsed.message)
      pushToast({ title: parsed.message, tone: parsed.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setRuleSaving(false)
    }
  }

  const handleDeleteRule = async () => {
    if (!deleteRuleTarget || !rulesView) return
    await apiDelete<ProxyRulesResponse>(
      `/api/account/domains/proxy-rules/${encodeURIComponent(deleteRuleTarget.domain)}`,
      {
        expectedRevision: rulesView.revision,
        path: deleteRuleTarget.path,
      },
    )
    await loadAll()
    pushToast({ title: t('xpanelDomains.common.deleted'), description: `${deleteRuleTarget.domain}${deleteRuleTarget.path}`, tone: 'ok' })
  }

  const openAddProjectDrawer = useCallback(() => {
    setEditingProject(null)
    setProjectName('')
    setProjectDomainsText('')
    setProjectPath('/')
    setProjectTarget('http://127.0.0.1:3000')
    setProjectHostHeader('client')
    setProjectWebsocket(true)
    setProjectCache(true)
    setProjectGzip(true)
    setProjectSsl(false)
    setProjectNote('')
    setProjectError(null)
    setProjectRevision(projectsView?.revision ?? '')
    setProjectDrawerOpen(true)
  }, [projectsView?.revision])

  const openEditProjectDrawer = useCallback((project: ProxyProjectItem) => {
    setEditingProject(project)
    setProjectName(project.name)
    setProjectDomainsText(project.domains.join(', '))
    setProjectPath(project.rules[0]?.path ?? '/')
    setProjectTarget(project.rules[0]?.target ?? 'http://127.0.0.1:3000')
    setProjectHostHeader(project.rules[0]?.hostHeader ?? 'client')
    setProjectWebsocket(project.rules[0]?.websocket ?? true)
    setProjectCache(project.cache)
    setProjectGzip(project.gzip)
    setProjectSsl(project.ssl.enabled)
    setProjectNote(project.note)
    setProjectError(null)
    setProjectRevision(projectsView?.revision ?? '')
    setProjectDrawerOpen(true)
  }, [projectsView?.revision])

  const handleSaveProject = async () => {
    if (!projectsView) return
    setProjectSaving(true)
    setProjectError(null)
    try {
      const domainList = projectDomainsText.split(',').map(s => s.trim().toLowerCase()).filter(Boolean)
      if (editingProject) {
        await apiPut<ProxyProjectsResponse>(`/api/account/proxy-projects/${editingProject.id}`, {
          expectedRevision: projectRevision,
          name: projectName.trim(),
          domains: domainList,
          note: projectNote.trim(),
          cache: projectCache,
          gzip: projectGzip,
          ssl: projectSsl,
        })
        await loadAll()
      } else {
        await apiPost<ProxyProjectsResponse>('/api/account/proxy-projects', {
          expectedRevision: projectRevision,
          name: projectName.trim(),
          domains: domainList,
          path: projectPath.trim() || '/',
          target: projectTarget.trim(),
          websocket: projectWebsocket,
          hostHeader: projectHostHeader,
          cache: projectCache,
          gzip: projectGzip,
          ssl: projectSsl,
          note: projectNote.trim(),
        })
        await loadAll()
      }
      setProjectDrawerOpen(false)
      pushToast({ title: t('xpanelDomains.common.saved'), tone: 'ok' })
    } catch (err) {
      const parsed = parseApiError(err, t('xpanelDomains.common.saveFailed'))
      setProjectError(parsed.message)
      pushToast({ title: parsed.message, tone: parsed.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setProjectSaving(false)
    }
  }

  const handleDeleteProject = async () => {
    if (!deleteProjectTarget || !projectsView) return
    await apiDelete<ProxyProjectsResponse>(`/api/account/proxy-projects/${deleteProjectTarget.id}`, {
      expectedRevision: projectsView.revision,
    })
    await loadAll()
    pushToast({ title: t('xpanelDomains.common.deleted'), description: deleteProjectTarget.name, tone: 'ok' })
  }

  const domainColumns = useMemo<DataTableColumn<DomainItem>[]>(() => [
    {
      id: 'domain',
      header: t('xpanelDomains.common.domain'),
      sortValue: d => d.name,
      mobileRole: 'primary',
      cell: d => <span className="font-semibold text-text"><Bdi>{d.name}</Bdi></span>,
    },
    {
      id: 'siteType',
      header: t('xpanelDomains.reverseProxy.servingMode'),
      sortValue: d => d.siteType,
      mobileRole: 'metric',
      cell: d => (
        <StatusBadge
          tone={d.siteType === 'proxy' ? 'info' : 'neutral'}
          label={
            d.siteType === 'proxy'
              ? t('xpanelDomains.reverseProxy.modeProxy')
              : d.siteType === 'static'
                ? t('xpanelDomains.reverseProxy.modeStatic')
                : t('xpanelDomains.reverseProxy.modePhp')
          }
        />
      ),
    },
    {
      id: 'upstream',
      header: t('xpanelDomains.reverseProxy.upstreamUrl'),
      sortValue: d => d.upstream ?? '',
      mobileRole: 'secondary',
      cell: d => (
        d.upstream ? <span className="font-mono text-[13px] text-text-2"><Bdi>{d.upstream}</Bdi></span> : <span className="text-muted">—</span>
      ),
    },
  ], [t])

  const domainActions = useMemo<readonly RowAction<DomainItem>[]>(() => [
    {
      id: 'configure',
      action: (d) => {
        const blocked = d.kind === 'alias' || Boolean(d.redirect) || aliasParentIds.has(d.id) || !['php', 'static', 'proxy'].includes(d.siteType)
        return (
          <Button
            variant="secondary"
            size="sm"
            disabled={blocked}
            onClick={() => openModeDrawer(d)}
          >
            {t('xpanelDomains.reverseProxy.configureProxy')}
          </Button>
        )
      },
    },
  ], [t, aliasParentIds, openModeDrawer])

  const ruleColumns = useMemo<DataTableColumn<ProxyRuleItem>[]>(() => [
    {
      id: 'domain',
      header: t('xpanelDomains.common.domain'),
      sortValue: r => r.domain,
      mobileRole: 'primary',
      cell: r => <span className="font-semibold text-text"><Bdi>{r.domain}</Bdi></span>,
    },
    {
      id: 'path',
      header: t('xpanelDomains.reverseProxy.pathPrefix'),
      sortValue: r => r.path,
      mobileRole: 'secondary',
      cell: r => <span className="font-mono text-text"><Bdi>{r.path}</Bdi></span>,
    },
    {
      id: 'target',
      header: t('xpanelDomains.reverseProxy.upstreamUrl'),
      sortValue: r => r.target,
      cell: r => <span className="font-mono text-[13px] text-text-2"><Bdi>{r.target}</Bdi></span>,
    },
    {
      id: 'ws',
      header: t('xpanelDomains.reverseProxy.websocketLabel'),
      mobileRole: 'metric',
      cell: r => <StatusBadge tone={r.websocket ? 'ok' : 'neutral'} label={r.websocket ? t('xpanelDomains.common.yes') : t('xpanelDomains.common.no')} />,
    },
  ], [t])

  const ruleActions = useMemo<readonly RowAction<ProxyRuleItem>[]>(() => [
    {
      id: 'menu',
      action: r => (
        <ActionMenu
          items={[
            {
              id: 'edit',
              label: t('common.edit'),
              icon: <Pencil className="size-4" />,
              onSelect: () => openEditRuleDrawer(r),
            },
            {
              id: 'delete',
              label: t('common.delete'),
              icon: <Trash2 className="size-4" />,
              destructive: true,
              onSelect: () => setDeleteRuleTarget(r),
            },
          ]}
        />
      ),
    },
  ], [t, openEditRuleDrawer])

  const projectColumns = useMemo<DataTableColumn<ProxyProjectItem>[]>(() => [
    {
      id: 'name',
      header: t('xpanelDomains.reverseProxy.projectName'),
      sortValue: p => p.name,
      mobileRole: 'primary',
      cell: p => <span className="font-semibold text-text">{p.name}</span>,
    },
    {
      id: 'domains',
      header: t('xpanelDomains.reverseProxy.projectDomains'),
      mobileRole: 'secondary',
      cell: p => <span className="font-mono text-[13px] text-text-2"><Bdi>{p.domains.join(', ')}</Bdi></span>,
    },
    {
      id: 'rules',
      header: t('xpanelDomains.reverseProxy.rulesCount'),
      numeric: true,
      sortValue: p => p.rules.length,
      mobileRole: 'metric',
      cell: p => <span className="tabular-nums text-text">{formatNumber(p.rules.length, locale)}</span>,
    },
  ], [t, locale])

  const projectActions = useMemo<readonly RowAction<ProxyProjectItem>[]>(() => [
    {
      id: 'menu',
      action: p => (
        <ActionMenu
          items={[
            {
              id: 'edit',
              label: t('common.edit'),
              icon: <Pencil className="size-4" />,
              onSelect: () => openEditProjectDrawer(p),
            },
            {
              id: 'delete',
              label: t('common.delete'),
              icon: <Trash2 className="size-4" />,
              destructive: true,
              onSelect: () => setDeleteProjectTarget(p),
            },
          ]}
        />
      ),
    },
  ], [t, openEditProjectDrawer])

  const tabItems = useMemo<TabItem[]>(() => [
    {
      value: 'domain-mode',
      label: t('xpanelDomains.reverseProxy.tabDomainMode'),
      content: (
        <DataTable
          rows={domains}
          columns={domainColumns}
          rowActions={domainActions}
          getRowId={d => d.id}
          getRowLabel={d => d.name}
          searchable
          searchPlaceholder={t('xpanelDomains.domains.searchPlaceholder')}
          searchMatcher={(d, q) => d.name.toLowerCase().includes(q) || (d.upstream?.toLowerCase().includes(q) ?? false)}
        />
      ),
    },
    {
      value: 'path-rules',
      label: t('xpanelDomains.reverseProxy.tabPathRules'),
      content: (
        <DataTable
          rows={rulesView?.rules ?? []}
          columns={ruleColumns}
          rowActions={ruleActions}
          getRowId={r => `${r.domain}:${r.path}`}
          getRowLabel={r => `${r.domain}${r.path}`}
          searchable
          searchPlaceholder={t('xpanelDomains.redirects.searchPlaceholder')}
          searchMatcher={(r, q) => r.domain.toLowerCase().includes(q) || r.path.toLowerCase().includes(q) || r.target.toLowerCase().includes(q)}
        />
      ),
    },
    {
      value: 'projects',
      label: t('xpanelDomains.reverseProxy.tabProjects'),
      content: (
        <DataTable
          rows={projectsView?.projects ?? []}
          columns={projectColumns}
          rowActions={projectActions}
          getRowId={p => p.id}
          getRowLabel={p => p.name}
          searchable
          searchPlaceholder={t('xpanelDomains.domains.searchPlaceholder')}
          searchMatcher={(p, q) => p.name.toLowerCase().includes(q) || p.domains.some(d => d.includes(q))}
        />
      ),
    },
  ], [t, domains, domainColumns, domainActions, rulesView?.rules, ruleColumns, ruleActions, projectsView?.projects, projectColumns, projectActions])

  const primaryAction = useMemo(() => {
    if (activeTab === 'projects') {
      return {
        label: t('xpanelDomains.reverseProxy.addProject'),
        icon: <Plus className="size-4" />,
        onClick: openAddProjectDrawer,
      }
    }
    if (activeTab === 'path-rules') {
      return {
        label: t('xpanelDomains.reverseProxy.addPathRule'),
        icon: <Plus className="size-4" />,
        disabled: eligibleRuleDomains.length === 0,
        onClick: openAddRuleDrawer,
      }
    }
    return {
      label: t('xpanelDomains.reverseProxy.addPathRule'),
      icon: <Plus className="size-4" />,
      disabled: eligibleRuleDomains.length === 0,
      onClick: () => {
        setActiveTab('path-rules')
        openAddRuleDrawer()
      },
    }
  }, [activeTab, t, eligibleRuleDomains.length, openAddProjectDrawer, openAddRuleDrawer])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={page.disposition ?? 'verified'} />}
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
      />

      {loadError ? (
        <ErrorState
          message={loadError}
          hostGated={dataError instanceof ApiError && dataError.hostGated}
          onRetry={loadAll}
        />
      ) : loading && !domainWorkspace ? (
        <TableSkeleton rows={5} columns={4} />
      ) : (
        <Tabs items={tabItems} value={activeTab} onValueChange={setActiveTab} />
      )}

      <Drawer
        open={Boolean(modeTarget)}
        onOpenChange={(open) => {
          if (!open && !modeSaving) setModeTarget(null)
        }}
        title={modeTarget ? modeTarget.name : t('xpanelDomains.reverseProxy.configureProxy')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setModeTarget(null)} disabled={modeSaving}>
              {t('common.cancel')}
            </Button>
            <Button
              variant="primary"
              loading={modeSaving}
              onClick={() => {
                void handleSaveDomainMode()
              }}
            >
              {t('common.save')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          {modeError && <ErrorState message={modeError} />}
          <Field label={t('xpanelDomains.reverseProxy.servingMode')}>
            {({ id }) => (
              <Select
                id={id}
                value={modeSiteType}
                onValueChange={v => setModeSiteType(v as 'proxy' | 'php' | 'static')}
                options={[
                  { value: 'proxy', label: t('xpanelDomains.reverseProxy.modeProxy') },
                  { value: 'php', label: t('xpanelDomains.reverseProxy.modePhp') },
                  { value: 'static', label: t('xpanelDomains.reverseProxy.modeStatic') },
                ]}
              />
            )}
          </Field>

          {modeSiteType === 'proxy' && (
            <>
              <Field label={t('xpanelDomains.reverseProxy.upstreamUrl')} required hint={t('xpanelDomains.reverseProxy.upstreamHint')}>
                {({ id, describedBy }) => (
                  <Input
                    id={id}
                    aria-describedby={describedBy}
                    value={modeUpstream}
                    onChange={e => setModeUpstream(e.target.value)}
                    placeholder="http://127.0.0.1:3000"
                    technicalLtr
                  />
                )}
              </Field>
              <Field label={t('xpanelDomains.reverseProxy.hostHeaderLabel')}>
                {({ id }) => (
                  <Select
                    id={id}
                    value={modeHostHeader}
                    onValueChange={v => setModeHostHeader(v as 'client' | 'upstream')}
                    options={[
                      { value: 'client', label: t('xpanelDomains.reverseProxy.hostClient') },
                      { value: 'upstream', label: t('xpanelDomains.reverseProxy.hostUpstream') },
                    ]}
                  />
                )}
              </Field>
              <Switch
                label={t('xpanelDomains.reverseProxy.websocketLabel')}
                description={t('xpanelDomains.reverseProxy.websocketDesc')}
                checked={modeWebsocket}
                onCheckedChange={setModeWebsocket}
              />

              <div className="space-y-3 pt-2 border-t border-line">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-[14px] leading-[22px] font-medium text-text">
                    {t('xpanelDomains.reverseProxy.customHeadersLabel')}
                  </span>
                  <Button
                    variant="secondary"
                    size="sm"
                    disabled={modeHeaders.length >= 8}
                    onClick={() => setModeHeaders(prev => [...prev, { name: '', value: '' }])}
                  >
                    {t('xpanelDomains.reverseProxy.addHeader')}
                  </Button>
                </div>
                {modeHeaders.map((hdr, idx) => (
                  <div key={idx} className="grid grid-cols-1 sm:grid-cols-5 gap-2 items-end">
                    <div className="sm:col-span-2">
                      <Field label={t('xpanelDomains.reverseProxy.headerName')}>
                        {({ id }) => (
                          <Input
                            id={id}
                            value={hdr.name}
                            onChange={e => setModeHeaders(prev => prev.map((item, i) => (i === idx ? { ...item, name: e.target.value } : item)))}
                            placeholder="X-Forwarded-Prefix"
                            technicalLtr
                          />
                        )}
                      </Field>
                    </div>
                    <div className="sm:col-span-2">
                      <Field label={t('xpanelDomains.reverseProxy.headerValue')}>
                        {({ id }) => (
                          <Input
                            id={id}
                            value={hdr.value}
                            onChange={e => setModeHeaders(prev => prev.map((item, i) => (i === idx ? { ...item, value: e.target.value } : item)))}
                            placeholder="/app"
                            technicalLtr
                          />
                        )}
                      </Field>
                    </div>
                    <div>
                      <Button
                        variant="ghost"
                        size="sm"
                        iconOnly
                        aria-label={t('xpanelDomains.common.remove')}
                        onClick={() => setModeHeaders(prev => prev.filter((_, i) => i !== idx))}
                      >
                        <Trash2 className="size-4 text-bad" />
                      </Button>
                    </div>
                  </div>
                ))}
              </div>
            </>
          )}
        </div>
      </Drawer>

      <Drawer
        open={ruleDrawerOpen}
        onOpenChange={(open) => {
          if (!open && !ruleSaving) setRuleDrawerOpen(false)
        }}
        title={editingRule ? t('xpanelDomains.reverseProxy.configureProxy') : t('xpanelDomains.reverseProxy.addPathRule')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setRuleDrawerOpen(false)} disabled={ruleSaving}>
              {t('common.cancel')}
            </Button>
            <Button
              variant="primary"
              loading={ruleSaving}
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
          {ruleError && <ErrorState message={ruleError} />}
          {!editingRule && (
            <Field label={t('xpanelDomains.common.domain')} required>
              {({ id }) => (
                <Select
                  id={id}
                  value={ruleDomainId}
                  onValueChange={setRuleDomainId}
                  options={eligibleRuleDomains.map(d => ({ value: d.id, label: d.name }))}
                />
              )}
            </Field>
          )}
          <Field label={t('xpanelDomains.reverseProxy.pathPrefix')} required>
            {({ id }) => (
              <Input
                id={id}
                value={rulePath}
                onChange={e => setRulePath(e.target.value)}
                disabled={Boolean(editingRule)}
                placeholder="/api"
                technicalLtr
              />
            )}
          </Field>
          <Field label={t('xpanelDomains.reverseProxy.upstreamUrl')} required hint={t('xpanelDomains.reverseProxy.upstreamHint')}>
            {({ id, describedBy }) => (
              <Input
                id={id}
                aria-describedby={describedBy}
                value={ruleTarget}
                onChange={e => setRuleTarget(e.target.value)}
                placeholder="http://127.0.0.1:3000"
                technicalLtr
              />
            )}
          </Field>
          <Field label={t('xpanelDomains.reverseProxy.hostHeaderLabel')}>
            {({ id }) => (
              <Select
                id={id}
                value={ruleHostHeader}
                onValueChange={v => setRuleHostHeader(v as 'client' | 'upstream')}
                options={[
                  { value: 'client', label: t('xpanelDomains.reverseProxy.hostClient') },
                  { value: 'upstream', label: t('xpanelDomains.reverseProxy.hostUpstream') },
                ]}
              />
            )}
          </Field>
          <Switch
            label={t('xpanelDomains.reverseProxy.websocketLabel')}
            description={t('xpanelDomains.reverseProxy.websocketDesc')}
            checked={ruleWebsocket}
            onCheckedChange={setRuleWebsocket}
          />
        </div>
      </Drawer>

      <Drawer
        open={projectDrawerOpen}
        onOpenChange={(open) => {
          if (!open && !projectSaving) setProjectDrawerOpen(false)
        }}
        title={editingProject ? t('xpanelDomains.reverseProxy.editProject') : t('xpanelDomains.reverseProxy.addProject')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setProjectDrawerOpen(false)} disabled={projectSaving}>
              {t('common.cancel')}
            </Button>
            <Button
              variant="primary"
              loading={projectSaving}
              onClick={() => {
                void handleSaveProject()
              }}
            >
              {t('common.save')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          {projectError && <ErrorState message={projectError} />}
          <Field label={t('xpanelDomains.reverseProxy.projectName')} required>
            {({ id }) => (
              <Input id={id} value={projectName} onChange={e => setProjectName(e.target.value)} maxLength={64} />
            )}
          </Field>
          <Field label={t('xpanelDomains.reverseProxy.projectDomains')} required hint={t('xpanelDomains.reverseProxy.projectDomainsHint')}>
            {({ id, describedBy }) => (
              <Input
                id={id}
                aria-describedby={describedBy}
                value={projectDomainsText}
                onChange={e => setProjectDomainsText(e.target.value)}
                placeholder="app.example.com"
                technicalLtr
              />
            )}
          </Field>
          {!editingProject && (
            <>
              <Field label={t('xpanelDomains.reverseProxy.pathPrefix')}>
                {({ id }) => (
                  <Input id={id} value={projectPath} onChange={e => setProjectPath(e.target.value)} placeholder="/" technicalLtr />
                )}
              </Field>
              <Field label={t('xpanelDomains.reverseProxy.upstreamUrl')} required>
                {({ id }) => (
                  <Input id={id} value={projectTarget} onChange={e => setProjectTarget(e.target.value)} placeholder="http://127.0.0.1:3000" technicalLtr />
                )}
              </Field>
              <Field label={t('xpanelDomains.reverseProxy.hostHeaderLabel')}>
                {({ id }) => (
                  <Select
                    id={id}
                    value={projectHostHeader}
                    onValueChange={v => setProjectHostHeader(v as 'client' | 'upstream')}
                    options={[
                      { value: 'client', label: t('xpanelDomains.reverseProxy.hostClient') },
                      { value: 'upstream', label: t('xpanelDomains.reverseProxy.hostUpstream') },
                    ]}
                  />
                )}
              </Field>
              <Switch
                label={t('xpanelDomains.reverseProxy.websocketLabel')}
                checked={projectWebsocket}
                onCheckedChange={setProjectWebsocket}
              />
            </>
          )}
          <Switch label={t('xpanelDomains.reverseProxy.proxyCache')} checked={projectCache} onCheckedChange={setProjectCache} />
          <Switch label={t('xpanelDomains.reverseProxy.proxyGzip')} checked={projectGzip} onCheckedChange={setProjectGzip} />
          <Switch label={t('xpanelDomains.reverseProxy.projectSsl')} checked={projectSsl} onCheckedChange={setProjectSsl} />
          <Field label={t('xpanelDomains.reverseProxy.projectNote')}>
            {({ id }) => (
              <Input id={id} value={projectNote} onChange={e => setProjectNote(e.target.value)} maxLength={256} />
            )}
          </Field>
        </div>
      </Drawer>

      <ConfirmDialog
        reversible={false}
        open={Boolean(deleteRuleTarget)}
        onOpenChange={(open) => {
          if (!open) setDeleteRuleTarget(null)
        }}
        title={t('xpanelDomains.reverseProxy.deleteRuleTitle')}
        description={t('xpanelDomains.reverseProxy.deleteRuleDesc')}
        targetLabel={deleteRuleTarget ? `${deleteRuleTarget.domain}${deleteRuleTarget.path}` : ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={handleDeleteRule}
      />

      <ConfirmDialog
        reversible={false}
        open={Boolean(deleteProjectTarget)}
        onOpenChange={(open) => {
          if (!open) setDeleteProjectTarget(null)
        }}
        title={t('xpanelDomains.reverseProxy.deleteProjectTitle')}
        description={t('xpanelDomains.reverseProxy.deleteProjectDesc')}
        targetLabel={deleteProjectTarget?.name ?? ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={handleDeleteProject}
      />
    </div>
  )
}
