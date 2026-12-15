import { Play, Plus, RefreshCw, Square, Trash2 } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { useSearchParams } from 'react-router'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  ConfirmDialog,
  EmptyState,
  ErrorState,
  Field,
  Input,
  LiveReadState,
  PageHeader,
  Select,
  Skeleton,
  StatusBadge,
  Switch,
  Tabs,
  useToast,
  type TabItem,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPatch, apiPut } from '../../../lib/api-client.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useDomainCopy } from './labels.ts'
import { TextareaField, parseApiError, useDomainHeader } from './shared.tsx'
import type {
  DomainCustomConfig,
  DomainItem,
  DomainWorkspaceResponse,
  FpmMode,
  PhpHandler,
  SiteDenyRule,
  SiteOptions,
  SiteSettingsResponse,
  WorkspacePageProps,
} from './types.ts'

const PHP_VERSIONS = ['8.4', '8.3', '8.2', '8.1', '8.0', '7.4'] as const

function parseKeyValueLines(raw: string, separator: '=' | ':'): Record<string, string> {
  const result: Record<string, string> = {}
  for (const line of raw.split('\n')) {
    const trimmed = line.trim()
    if (!trimmed) continue
    const idx = trimmed.indexOf(separator)
    if (idx <= 0) continue
    const key = trimmed.slice(0, idx).trim()
    const value = trimmed.slice(idx + 1).trim()
    if (key) result[key] = value
  }
  return result
}

function formatKeyValueLines(obj: Readonly<Record<string, string>> | undefined, separator: ' = ' | ': '): string {
  if (!obj) return ''
  return Object.entries(obj).map(([k, v]) => `${k}${separator}${v}`).join('\n')
}

export function SiteSettingsPage(props: WorkspacePageProps) {
  const { page } = props
  const { t } = useI18n()
  const { copy } = useDomainCopy()
  const { pageTitle, breadcrumbs } = useDomainHeader(props)
  const { pushToast } = useToast()
  const [searchParams, setSearchParams] = useSearchParams()

  const [workspace, setWorkspace] = useState<DomainWorkspaceResponse | null>(null)
  const [selectedId, setSelectedId] = useState('')
  const [siteDetail, setSiteDetail] = useState<SiteSettingsResponse | null>(null)
  const [loading, setLoading] = useState(true)
  const [detailLoading, setDetailLoading] = useState(false)
  const [loadError, setLoadError] = useState<string | null>(null)
  const [actionError, setActionError] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const [resetCustomOpen, setResetCustomOpen] = useState(false)

  // General & Lifecycle form state
  const [docRoot, setDocRoot] = useState('')
  const [runDirectory, setRunDirectory] = useState('')
  const [unlimitedQuota, setUnlimitedQuota] = useState(true)
  const [pathQuotaMb, setPathQuotaMb] = useState('1024')
  const [expiresAt, setExpiresAt] = useState('')
  const [recordVisitorLog, setRecordVisitorLog] = useState(true)
  const [stoppedMessage, setStoppedMessage] = useState('')

  // PHP & Isolation form state
  const [phpVersion, setPhpVersion] = useState('8.3')
  const [phpHandler, setPhpHandler] = useState<PhpHandler>('fpm')
  const [fpmMode, setFpmMode] = useState<FpmMode>('ondemand')
  const [fpmMaxChildren, setFpmMaxChildren] = useState('4')
  const [fpmMaxRequests, setFpmMaxRequests] = useState('500')
  const [fpmIdleTimeout, setFpmIdleTimeout] = useState('10')
  const [isolated, setIsolated] = useState(false)

  // Server Directives form state
  const [nginxInclude, setNginxInclude] = useState('')
  const [apacheInclude, setApacheInclude] = useState('')
  const [userIniText, setUserIniText] = useState('')
  const [customHeadersText, setCustomHeadersText] = useState('')
  const [cacheBypassText, setCacheBypassText] = useState('')

  // Traffic & Deny Rules state
  const [siteConnections, setSiteConnections] = useState('')
  const [ipConnections, setIpConnections] = useState('')
  const [rateKb, setRateKb] = useState('')
  const [denyRules, setDenyRules] = useState<readonly SiteDenyRule[]>([])
  const [newDenyName, setNewDenyName] = useState('')
  const [newDenyDir, setNewDenyDir] = useState('')
  const [newDenyExt, setNewDenyExt] = useState('')

  const syncDomainIntoForms = useCallback((domain: DomainItem, detail?: SiteSettingsResponse | null) => {
    setDocRoot(domain.docRoot)
    setRunDirectory(domain.site?.runDirectory ?? '')
    setUnlimitedQuota(domain.pathQuotaMb === 'unlimited')
    setPathQuotaMb(typeof domain.pathQuotaMb === 'number' ? String(domain.pathQuotaMb) : '1024')
    setExpiresAt(domain.expiresAt ? domain.expiresAt.slice(0, 10) : '')
    setRecordVisitorLog(domain.site?.visitorLogOff !== true)
    setStoppedMessage(domain.site?.stoppedMessage ?? '')

    setPhpVersion(domain.php?.version ?? '8.3')
    setPhpHandler(domain.php?.handler ?? 'fpm')
    setFpmMode(domain.php?.fpm?.mode ?? 'ondemand')
    setFpmMaxChildren(String(domain.php?.fpm?.maxChildren ?? 4))
    setFpmMaxRequests(String(domain.php?.fpm?.maxRequests ?? 500))
    setFpmIdleTimeout(String(domain.php?.fpm?.processIdleTimeoutSec ?? 10))
    setIsolated(domain.site?.isolated === true)

    setSiteConnections(domain.site?.traffic?.siteConnections ? String(domain.site.traffic.siteConnections) : '')
    setIpConnections(domain.site?.traffic?.ipConnections ? String(domain.site.traffic.ipConnections) : '')
    setRateKb(domain.site?.traffic?.rateKbPerConnection ? String(domain.site.traffic.rateKbPerConnection) : '')
    setDenyRules(domain.site?.denyRules ?? [])

    const cfg: DomainCustomConfig | undefined = detail?.customConfigView
    setNginxInclude(cfg?.nginxInclude ?? '')
    setApacheInclude(cfg?.apacheInclude ?? '')
    setUserIniText(formatKeyValueLines(cfg?.userIni, ' = '))
    setCustomHeadersText(formatKeyValueLines(cfg?.customHeaders, ': '))
    setCacheBypassText((cfg?.cacheBypassPaths ?? []).join('\n'))
  }, [])

  const loadWorkspace = useCallback(async () => {
    setLoading(true)
    setLoadError(null)
    try {
      const data = await apiGet<DomainWorkspaceResponse>('/api/domains')
      setWorkspace(data)
      const requested = searchParams.get('domain')
      const matched = data.domains.find(d => d.id === requested) ?? data.domains[0]
      if (matched) {
        setSelectedId(matched.id)
      }
    } catch (err) {
      setLoadError(parseApiError(err, t('states.errorDefaultBody')).message)
    } finally {
      setLoading(false)
    }
  }, [searchParams, t])

  useEffect(() => {
    void loadWorkspace()
  }, [loadWorkspace])

  const selectedDomain = useMemo(
    () => workspace?.domains.find(d => d.id === selectedId) ?? null,
    [workspace?.domains, selectedId],
  )

  const loadDomainDetail = useCallback(async (domain: DomainItem) => {
    setDetailLoading(true)
    setActionError(null)
    try {
      const detail = await apiGet<SiteSettingsResponse>(`/api/domains/${domain.id}/site-settings`)
      setSiteDetail(detail)
      syncDomainIntoForms(domain, detail)
    } catch (err) {
      setSiteDetail(null)
      syncDomainIntoForms(domain, null)
      setActionError(parseApiError(err, t('states.errorDefaultBody')).message)
    } finally {
      setDetailLoading(false)
    }
  }, [syncDomainIntoForms, t])

  useEffect(() => {
    if (selectedDomain) {
      void loadDomainDetail(selectedDomain)
    }
  }, [selectedDomain, loadDomainDetail])

  const buildSiteOptionsPatch = useCallback((overrides: Partial<SiteOptions> & { clearIsolated?: boolean; clearRunDir?: boolean; clearVisitorLogOff?: boolean; clearStoppedMsg?: boolean; clearTraffic?: boolean; clearDeny?: boolean } = {}): SiteOptions => {
    const existing = selectedDomain?.site ?? {}
    const nextRunDir = overrides.clearRunDir ? undefined : (overrides.runDirectory ?? existing.runDirectory)
    const nextIsolated = overrides.clearIsolated ? undefined : (overrides.isolated ?? existing.isolated)
    const nextVisitorLogOff = overrides.clearVisitorLogOff ? undefined : (overrides.visitorLogOff ?? existing.visitorLogOff)
    const nextStoppedMsg = overrides.clearStoppedMsg ? undefined : (overrides.stoppedMessage ?? existing.stoppedMessage)
    const nextTraffic = overrides.clearTraffic ? undefined : (overrides.traffic ?? existing.traffic)
    const nextDeny = overrides.clearDeny ? undefined : (overrides.denyRules ?? existing.denyRules)
    return {
      ...(nextRunDir ? { runDirectory: nextRunDir } : {}),
      ...(nextIsolated ? { isolated: true as const } : {}),
      ...(nextVisitorLogOff ? { visitorLogOff: true as const } : {}),
      ...(nextStoppedMsg ? { stoppedMessage: nextStoppedMsg } : {}),
      ...(nextTraffic ? { traffic: nextTraffic } : {}),
      ...(nextDeny && nextDeny.length > 0 ? { denyRules: nextDeny } : {}),
      ...(existing.expiryReminder ? { expiryReminder: existing.expiryReminder } : {}),
    }
  }, [selectedDomain])

  const handleSaveGeneral = async () => {
    if (!selectedDomain || !workspace) return
    setSaving(true)
    setActionError(null)
    try {
      const parsedQuota = unlimitedQuota ? 'unlimited' : Number(pathQuotaMb)
      const sitePatch = buildSiteOptionsPatch({
        runDirectory: runDirectory.trim() || undefined,
        clearRunDir: !runDirectory.trim(),
        visitorLogOff: recordVisitorLog ? undefined : true,
        clearVisitorLogOff: recordVisitorLog,
        stoppedMessage: stoppedMessage.trim() || undefined,
        clearStoppedMsg: !stoppedMessage.trim(),
      })
      const res = await apiPut<DomainWorkspaceResponse & SiteSettingsResponse>(
        `/api/domains/${selectedDomain.id}/site-settings`,
        {
          expectedRevision: workspace.revision,
          docRoot: docRoot.trim(),
          expiresAt: expiresAt.trim() ? expiresAt.trim() : null,
          pathQuotaMb: parsedQuota,
          site: sitePatch,
        },
      )
      if (res.domains && res.revision) setWorkspace(res)
      if (res.customConfigView) setSiteDetail(prev => prev ? { ...prev, customConfigView: res.customConfigView } : prev)
      pushToast({ title: copy.common.saved, tone: 'ok' })
    } catch (err) {
      const parsed = parseApiError(err, copy.common.saveFailed)
      setActionError(parsed.message)
      pushToast({ title: parsed.message, tone: parsed.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setSaving(false)
    }
  }

  const handleTogglePower = async (suspend: boolean) => {
    if (!selectedDomain || !workspace) return
    setSaving(true)
    setActionError(null)
    try {
      const res = await apiPut<DomainWorkspaceResponse>(`/api/domains/${selectedDomain.id}/site-settings`, {
        expectedRevision: workspace.revision,
        suspended: suspend,
      })
      if (res.domains && res.revision) setWorkspace(res)
      pushToast({ title: copy.common.saved, tone: 'ok' })
    } catch (err) {
      const parsed = parseApiError(err, copy.common.saveFailed)
      setActionError(parsed.message)
      pushToast({ title: parsed.message, tone: parsed.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setSaving(false)
    }
  }

  const handleSavePhpAndIsolation = async () => {
    if (!selectedDomain || !workspace) return
    setSaving(true)
    setActionError(null)
    try {
      let latestRevision = workspace.revision
      const nextPhp = {
        ...selectedDomain.php,
        version: phpVersion,
        handler: phpHandler,
        fpm: {
          ...selectedDomain.php.fpm,
          mode: fpmMode,
          maxChildren: Number(fpmMaxChildren) || selectedDomain.php.fpm.maxChildren,
          maxRequests: Number(fpmMaxRequests) || 0,
          processIdleTimeoutSec: Number(fpmIdleTimeout) || 10,
        },
      }
      const phpChanged = JSON.stringify(nextPhp) !== JSON.stringify(selectedDomain.php)
      if (phpChanged) {
        const res = await apiPatch<DomainWorkspaceResponse>(`/api/domains/${selectedDomain.id}`, {
          expectedRevision: latestRevision,
          php: nextPhp,
        })
        if (res.domains && res.revision) {
          setWorkspace(res)
          latestRevision = res.revision
        }
      }

      const isolationChanged = isolated !== (selectedDomain.site?.isolated === true)
      if (isolationChanged) {
        const sitePatch = buildSiteOptionsPatch({
          isolated: isolated ? true : undefined,
          clearIsolated: !isolated,
        })
        const res = await apiPut<DomainWorkspaceResponse>(`/api/domains/${selectedDomain.id}/site-settings`, {
          expectedRevision: latestRevision,
          site: sitePatch,
        })
        if (res.domains && res.revision) setWorkspace(res)
      }
      pushToast({ title: copy.common.saved, tone: 'ok' })
    } catch (err) {
      const parsed = parseApiError(err, copy.common.saveFailed)
      setActionError(parsed.message)
      pushToast({ title: parsed.message, tone: parsed.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setSaving(false)
    }
  }

  const handleSaveDirectives = async () => {
    if (!selectedDomain) return
    setSaving(true)
    setActionError(null)
    try {
      const res = await apiPut<{ config: DomainCustomConfig }>(`/api/domains/${selectedDomain.id}/custom-config`, {
        nginxInclude,
        apacheInclude,
        userIni: parseKeyValueLines(userIniText, '='),
        customHeaders: parseKeyValueLines(customHeadersText, ':'),
        cacheBypassPaths: cacheBypassText.split('\n').map(s => s.trim()).filter(Boolean),
      })
      setSiteDetail(prev => prev ? { ...prev, customConfigView: res.config } : prev)
      pushToast({ title: copy.common.saved, tone: 'ok' })
    } catch (err) {
      const parsed = parseApiError(err, copy.common.saveFailed)
      setActionError(parsed.message)
      pushToast({ title: parsed.message, tone: parsed.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setSaving(false)
    }
  }

  const handleResetDirectives = async () => {
    if (!selectedDomain) return
    await apiDelete(`/api/domains/${selectedDomain.id}/custom-config`)
    await loadDomainDetail(selectedDomain)
    pushToast({ title: copy.common.saved, tone: 'ok' })
  }

  const handleAddDenyRule = () => {
    const name = newDenyName.trim()
    const directory = newDenyDir.trim()
    const extensions = newDenyExt.split(',').map(s => s.trim().replace(/^\./, '').toLowerCase()).filter(Boolean)
    if (!name || !directory || extensions.length === 0) return
    setDenyRules(prev => [...prev.filter(r => r.name !== name), { name, directory, extensions }])
    setNewDenyName('')
    setNewDenyDir('')
    setNewDenyExt('')
  }

  const handleSaveTrafficAndDeny = async () => {
    if (!selectedDomain || !workspace) return
    setSaving(true)
    setActionError(null)
    try {
      const sConn = siteConnections.trim() ? Number(siteConnections) : null
      const iConn = ipConnections.trim() ? Number(ipConnections) : null
      const rKb = rateKb.trim() ? Number(rateKb) : null
      const hasTraffic = sConn !== null || iConn !== null || rKb !== null
      const sitePatch = buildSiteOptionsPatch({
        traffic: hasTraffic ? { siteConnections: sConn, ipConnections: iConn, rateKbPerConnection: rKb } : undefined,
        clearTraffic: !hasTraffic,
        denyRules: denyRules.length > 0 ? denyRules : undefined,
        clearDeny: denyRules.length === 0,
      })
      const res = await apiPut<DomainWorkspaceResponse>(`/api/domains/${selectedDomain.id}/site-settings`, {
        expectedRevision: workspace.revision,
        site: sitePatch,
      })
      if (res.domains && res.revision) setWorkspace(res)
      pushToast({ title: copy.common.saved, tone: 'ok' })
    } catch (err) {
      const parsed = parseApiError(err, copy.common.saveFailed)
      setActionError(parsed.message)
      pushToast({ title: parsed.message, tone: parsed.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setSaving(false)
    }
  }

  const isAlias = selectedDomain?.kind === 'alias'
  const stoppedByAdmin = Boolean(selectedDomain?.suspended && !selectedDomain.site?.stoppedByOwner)

  const tabs = useMemo<TabItem[]>(() => {
    if (!selectedDomain) return []
    return [
      {
        value: 'general',
        label: copy.siteSettings.tabGeneral,
        content: (
          <div className="space-y-6">
            <Card>
              <CardHeader
                title={copy.siteSettings.tabGeneral}
                actions={
                  <StatusBadge
                    tone={selectedDomain.suspended ? 'bad' : 'ok'}
                    label={selectedDomain.suspended ? copy.common.suspended : copy.common.active}
                  />
                }
              />
              <CardBody>
                <div className="ds-form">
                  <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
                    <Field label={copy.siteSettings.docRootLabel}>
                      {({ id }) => (
                        <Input
                          id={id}
                          value={docRoot}
                          onChange={e => setDocRoot(e.target.value)}
                          disabled={isAlias || saving}
                          technicalLtr
                        />
                      )}
                    </Field>
                    <Field label={copy.siteSettings.runDirLabel} hint={copy.siteSettings.runDirHint}>
                      {({ id, describedBy }) => (
                        <Input
                          id={id}
                          aria-describedby={describedBy}
                          value={runDirectory}
                          onChange={e => setRunDirectory(e.target.value)}
                          placeholder="public"
                          disabled={isAlias || saving || selectedDomain.siteType === 'proxy'}
                          technicalLtr
                        />
                      )}
                    </Field>
                  </div>

                  <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
                    <Field
                      label={copy.siteSettings.pathQuotaLabel}
                      hint={siteDetail?.quota.state === 'ready' ? copy.siteSettings.quotaSupported : copy.siteSettings.quotaUnsupported}
                    >
                      {({ id, describedBy }) => (
                        <Input
                          id={id}
                          type="number"
                          min={1}
                          aria-describedby={describedBy}
                          value={pathQuotaMb}
                          onChange={e => setPathQuotaMb(e.target.value)}
                          disabled={isAlias || unlimitedQuota || saving || siteDetail?.quota.state !== 'ready'}
                          technicalLtr
                        />
                      )}
                    </Field>
                    <Field label={copy.siteSettings.expiresAtLabel} hint={copy.siteSettings.expiresAtHint}>
                      {({ id, describedBy }) => (
                        <Input
                          id={id}
                          type="date"
                          aria-describedby={describedBy}
                          value={expiresAt}
                          onChange={e => setExpiresAt(e.target.value)}
                          disabled={isAlias || saving}
                          technicalLtr
                        />
                      )}
                    </Field>
                  </div>

                  <Switch
                    label={copy.siteSettings.unlimitedQuotaLabel}
                    checked={unlimitedQuota}
                    onCheckedChange={setUnlimitedQuota}
                    disabled={isAlias || saving}
                  />

                  <Switch
                    label={copy.siteSettings.visitorLogLabel}
                    description={copy.siteSettings.visitorLogDesc}
                    checked={recordVisitorLog}
                    onCheckedChange={setRecordVisitorLog}
                    disabled={isAlias || saving}
                  />

                  <Field label={copy.siteSettings.stoppedMessageLabel}>
                    {({ id }) => (
                      <Input
                        id={id}
                        value={stoppedMessage}
                        onChange={e => setStoppedMessage(e.target.value)}
                        maxLength={1000}
                        disabled={isAlias || saving}
                      />
                    )}
                  </Field>
                </div>
              </CardBody>
              <CardFooter>
                <div className="flex flex-wrap items-center justify-between gap-3 w-full">
                  <div className="flex flex-wrap items-center gap-2">
                    {selectedDomain.suspended ? (
                      <Button
                        variant="secondary"
                        leadingIcon={<Play className="size-4" />}
                        disabled={saving || stoppedByAdmin}
                        onClick={() => {
                          void handleTogglePower(false)
                        }}
                      >
                        {copy.siteSettings.startSite}
                      </Button>
                    ) : (
                      <Button
                        variant="danger"
                        leadingIcon={<Square className="size-4" />}
                        disabled={saving}
                        onClick={() => {
                          void handleTogglePower(true)
                        }}
                      >
                        {copy.siteSettings.stopSite}
                      </Button>
                    )}
                    {stoppedByAdmin && (
                      <span className="text-[13px] leading-[20px] text-warn">
                        {copy.siteSettings.stoppedByAdminNote}
                      </span>
                    )}
                  </div>
                  <Button
                    variant="primary"
                    loading={saving}
                    disabled={isAlias}
                    onClick={() => {
                      void handleSaveGeneral()
                    }}
                  >
                    {copy.siteSettings.saveGeneral}
                  </Button>
                </div>
              </CardFooter>
            </Card>
          </div>
        ),
      },
      {
        value: 'php',
        label: copy.siteSettings.tabPhp,
        content: (
          <Card>
            <CardHeader title={copy.siteSettings.tabPhp} />
            <CardBody>
              <div className="ds-form">
                <div className="grid grid-cols-1 md:grid-cols-3 gap-4">
                  <Field label={copy.siteSettings.phpVersionLabel}>
                    {({ id }) => (
                      <Select
                        id={id}
                        value={phpVersion}
                        onValueChange={setPhpVersion}
                        disabled={isAlias || saving}
                        options={PHP_VERSIONS.map(v => ({ value: v, label: `PHP ${v}` }))}
                      />
                    )}
                  </Field>
                  <Field label={copy.siteSettings.phpHandlerLabel}>
                    {({ id }) => (
                      <Select
                        id={id}
                        value={phpHandler}
                        onValueChange={v => setPhpHandler(v as PhpHandler)}
                        disabled={isAlias || saving}
                        options={[
                          { value: 'fpm', label: 'PHP-FPM' },
                          { value: 'cgi', label: 'CGI' },
                        ]}
                      />
                    )}
                  </Field>
                  <Field label={copy.siteSettings.fpmModeLabel}>
                    {({ id }) => (
                      <Select
                        id={id}
                        value={fpmMode}
                        onValueChange={v => setFpmMode(v as FpmMode)}
                        disabled={isAlias || saving || phpHandler !== 'fpm'}
                        options={[
                          { value: 'ondemand', label: 'ondemand' },
                          { value: 'dynamic', label: 'dynamic' },
                          { value: 'static', label: 'static' },
                        ]}
                      />
                    )}
                  </Field>
                </div>

                <div className="grid grid-cols-1 md:grid-cols-3 gap-4">
                  <Field label={copy.siteSettings.fpmMaxChildrenLabel}>
                    {({ id }) => (
                      <Input
                        id={id}
                        type="number"
                        min={1}
                        value={fpmMaxChildren}
                        onChange={e => setFpmMaxChildren(e.target.value)}
                        disabled={isAlias || saving || phpHandler !== 'fpm'}
                        technicalLtr
                      />
                    )}
                  </Field>
                  <Field label={copy.siteSettings.fpmMaxRequestsLabel}>
                    {({ id }) => (
                      <Input
                        id={id}
                        type="number"
                        min={0}
                        value={fpmMaxRequests}
                        onChange={e => setFpmMaxRequests(e.target.value)}
                        disabled={isAlias || saving || phpHandler !== 'fpm'}
                        technicalLtr
                      />
                    )}
                  </Field>
                  <Field label={copy.siteSettings.fpmIdleTimeoutLabel}>
                    {({ id }) => (
                      <Input
                        id={id}
                        type="number"
                        min={1}
                        value={fpmIdleTimeout}
                        onChange={e => setFpmIdleTimeout(e.target.value)}
                        disabled={isAlias || saving || phpHandler !== 'fpm'}
                        technicalLtr
                      />
                    )}
                  </Field>
                </div>

                <Switch
                  label={copy.siteSettings.openBasedirLabel}
                  description={copy.siteSettings.openBasedirDesc}
                  checked={isolated}
                  onCheckedChange={setIsolated}
                  disabled={isAlias || saving || selectedDomain.siteType !== 'php'}
                />
              </div>
            </CardBody>
            <CardFooter>
              <Button
                variant="primary"
                loading={saving}
                disabled={isAlias}
                onClick={() => {
                  void handleSavePhpAndIsolation()
                }}
              >
                {copy.siteSettings.savePhp}
              </Button>
            </CardFooter>
          </Card>
        ),
      },
      {
        value: 'directives',
        label: copy.siteSettings.tabDirectives,
        content: (
          <Card>
            <CardHeader
              title={copy.siteSettings.tabDirectives}
              subtitle={copy.siteSettings.directivesSecurityNote}
            />
            <CardBody>
              <div className="ds-form">
                <div className="grid grid-cols-1 lg:grid-cols-2 gap-4">
                  <TextareaField
                    label={copy.siteSettings.nginxIncludeLabel}
                    value={nginxInclude}
                    onChange={setNginxInclude}
                    rows={6}
                    technicalLtr
                    disabled={saving}
                  />
                  <TextareaField
                    label={copy.siteSettings.apacheIncludeLabel}
                    value={apacheInclude}
                    onChange={setApacheInclude}
                    rows={6}
                    technicalLtr
                    disabled={saving}
                  />
                </div>
                <div className="grid grid-cols-1 lg:grid-cols-3 gap-4">
                  <TextareaField
                    label={copy.siteSettings.userIniLabel}
                    hint={copy.siteSettings.userIniHint}
                    value={userIniText}
                    onChange={setUserIniText}
                    rows={4}
                    technicalLtr
                    disabled={saving}
                  />
                  <TextareaField
                    label={copy.siteSettings.customHeadersLabel}
                    hint={copy.siteSettings.customHeadersHint}
                    value={customHeadersText}
                    onChange={setCustomHeadersText}
                    rows={4}
                    technicalLtr
                    disabled={saving}
                  />
                  <TextareaField
                    label={copy.siteSettings.cacheBypassLabel}
                    hint={copy.siteSettings.cacheBypassHint}
                    value={cacheBypassText}
                    onChange={setCacheBypassText}
                    rows={4}
                    technicalLtr
                    disabled={saving}
                  />
                </div>
              </div>
            </CardBody>
            <CardFooter>
              <Button
                variant="secondary"
                disabled={saving}
                onClick={() => setResetCustomOpen(true)}
              >
                {copy.siteSettings.resetDirectives}
              </Button>
              <Button
                variant="primary"
                loading={saving}
                onClick={() => {
                  void handleSaveDirectives()
                }}
              >
                {copy.siteSettings.saveDirectives}
              </Button>
            </CardFooter>
          </Card>
        ),
      },
      {
        value: 'traffic',
        label: copy.siteSettings.tabTraffic,
        content: (
          <Card>
            <CardHeader title={copy.siteSettings.tabTraffic} />
            <CardBody>
              <div className="space-y-6">
                <div className="space-y-4">
                  <h3 className="m-0 text-[16px] leading-[24px] font-semibold text-text">
                    {copy.siteSettings.trafficLimitTitle}
                  </h3>
                  <div className="grid grid-cols-1 md:grid-cols-3 gap-4">
                    <Field label={copy.siteSettings.siteConnectionsLabel}>
                      {({ id }) => (
                        <Input
                          id={id}
                          type="number"
                          min={1}
                          value={siteConnections}
                          onChange={e => setSiteConnections(e.target.value)}
                          disabled={isAlias || saving}
                          technicalLtr
                        />
                      )}
                    </Field>
                    <Field label={copy.siteSettings.ipConnectionsLabel}>
                      {({ id }) => (
                        <Input
                          id={id}
                          type="number"
                          min={1}
                          value={ipConnections}
                          onChange={e => setIpConnections(e.target.value)}
                          disabled={isAlias || saving}
                          technicalLtr
                        />
                      )}
                    </Field>
                    <Field label={copy.siteSettings.rateKbLabel}>
                      {({ id }) => (
                        <Input
                          id={id}
                          type="number"
                          min={1}
                          value={rateKb}
                          onChange={e => setRateKb(e.target.value)}
                          disabled={isAlias || saving}
                          technicalLtr
                        />
                      )}
                    </Field>
                  </div>
                </div>

                <div className="space-y-4 pt-4 border-t border-line">
                  <h3 className="m-0 text-[16px] leading-[24px] font-semibold text-text">
                    {copy.siteSettings.denyRulesTitle}
                  </h3>
                  {denyRules.length > 0 && (
                    <div className="space-y-2">
                      {denyRules.map(rule => (
                        <div
                          key={rule.name}
                          className="flex flex-wrap items-center justify-between gap-3 rounded-control border border-line bg-subtle px-3 py-2"
                        >
                          <div className="flex flex-wrap items-center gap-3 text-[13px] leading-[20px]">
                            <span className="font-semibold text-text">{rule.name}</span>
                            <span className="font-mono text-text-2"><Bdi>{rule.directory}</Bdi></span>
                            <span className="font-mono text-muted"><Bdi>{rule.extensions.join(', ')}</Bdi></span>
                          </div>
                          <Button
                            variant="ghost"
                            size="sm"
                            iconOnly
                            aria-label={`${copy.common.remove} ${rule.name}`}
                            disabled={isAlias || saving}
                            onClick={() => setDenyRules(prev => prev.filter(r => r.name !== rule.name))}
                          >
                            <Trash2 className="size-4 text-bad" />
                          </Button>
                        </div>
                      ))}
                    </div>
                  )}

                  <div className="grid grid-cols-1 md:grid-cols-4 gap-4 items-end">
                    <Field label={copy.siteSettings.denyRuleName}>
                      {({ id }) => (
                        <Input
                          id={id}
                          value={newDenyName}
                          onChange={e => setNewDenyName(e.target.value)}
                          placeholder="uploads_php"
                          disabled={isAlias || saving}
                          technicalLtr
                        />
                      )}
                    </Field>
                    <Field label={copy.siteSettings.denyRuleDir}>
                      {({ id }) => (
                        <Input
                          id={id}
                          value={newDenyDir}
                          onChange={e => setNewDenyDir(e.target.value)}
                          placeholder="/uploads"
                          disabled={isAlias || saving}
                          technicalLtr
                        />
                      )}
                    </Field>
                    <Field label={copy.siteSettings.denyRuleExt}>
                      {({ id }) => (
                        <Input
                          id={id}
                          value={newDenyExt}
                          onChange={e => setNewDenyExt(e.target.value)}
                          placeholder="php, phtml"
                          disabled={isAlias || saving}
                          technicalLtr
                        />
                      )}
                    </Field>
                    <div>
                      <Button
                        variant="secondary"
                        leadingIcon={<Plus className="size-4" />}
                        disabled={isAlias || saving || !newDenyName.trim() || !newDenyDir.trim() || !newDenyExt.trim()}
                        onClick={handleAddDenyRule}
                      >
                        {copy.siteSettings.addDenyRule}
                      </Button>
                    </div>
                  </div>
                </div>
              </div>
            </CardBody>
            <CardFooter>
              <Button
                variant="primary"
                loading={saving}
                disabled={isAlias}
                onClick={() => {
                  void handleSaveTrafficAndDeny()
                }}
              >
                {copy.siteSettings.saveTraffic}
              </Button>
            </CardFooter>
          </Card>
        ),
      },
    ]
  }, [
    selectedDomain,
    copy,
    docRoot,
    runDirectory,
    pathQuotaMb,
    unlimitedQuota,
    expiresAt,
    recordVisitorLog,
    stoppedMessage,
    siteDetail,
    isAlias,
    saving,
    stoppedByAdmin,
    phpVersion,
    phpHandler,
    fpmMode,
    fpmMaxChildren,
    fpmMaxRequests,
    fpmIdleTimeout,
    isolated,
    nginxInclude,
    apacheInclude,
    userIniText,
    customHeadersText,
    cacheBypassText,
    siteConnections,
    ipConnections,
    rateKb,
    denyRules,
    newDenyName,
    newDenyDir,
    newDenyExt,
  ])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={page.disposition ?? 'verified'} />}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              void loadWorkspace()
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
        <div className="space-y-4">
          <Skeleton heightClass="h-24" />
          <Skeleton heightClass="h-96" />
        </div>
      ) : !selectedDomain ? (
        <Card>
          <EmptyState title={t('states.emptyDefaultTitle')} description={copy.common.noDomains} />
        </Card>
      ) : (
        <div className="space-y-6">
          <Card>
            <div className="grid grid-cols-1 md:grid-cols-3 gap-4 items-end">
              <Field label={copy.common.selectDomain}>
                {({ id }) => (
                  <Select
                    id={id}
                    value={selectedId}
                    onValueChange={(next) => {
                      setSelectedId(next)
                      setSearchParams({ domain: next }, { replace: true })
                    }}
                    options={(workspace?.domains ?? []).map(d => ({ value: d.id, label: d.name }))}
                  />
                )}
              </Field>
              <div className="space-y-1">
                <span className="text-[12px] leading-[18px] text-muted">{copy.common.type}</span>
                <div className="text-[14px] leading-[22px] font-medium text-text">
                  <Bdi>{`${selectedDomain.kind} · ${selectedDomain.siteType}`}</Bdi>
                </div>
              </div>
              <div className="space-y-1">
                <span className="text-[12px] leading-[18px] text-muted">{copy.common.docRoot}</span>
                <div className="text-[13px] leading-[20px] font-mono text-text-2 truncate">
                  <Bdi>{selectedDomain.docRoot}</Bdi>
                </div>
              </div>
            </div>
            {isAlias && (
              <p className="mt-4 mb-0 text-[13px] leading-[20px] text-warn">
                {copy.siteSettings.aliasReadOnlyNotice}
              </p>
            )}
          </Card>

          {actionError && <ErrorState message={actionError} />}

          {detailLoading ? (
            <Skeleton heightClass="h-80" />
          ) : (
            <Tabs items={tabs} defaultValue="general" />
          )}
        </div>
      )}

      <ConfirmDialog
        open={resetCustomOpen}
        onOpenChange={setResetCustomOpen}
        title={copy.siteSettings.resetDirectives}
        description={copy.siteSettings.directivesSecurityNote}
        targetLabel={selectedDomain?.name}
        destructive
        onConfirm={handleResetDirectives}
      />
    </div>
  )
}
