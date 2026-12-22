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
  LiveFormNotice,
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
import { formatBytes } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { phpVersionChoices } from '../../../lib/php-versions.ts'
import { useLiveForm, useLiveResource, type LiveForm } from '../../../lib/live-resource.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import { FolderPathField, withoutHome } from '../files/FolderPathField.tsx'
import { TextareaField, parseApiError, useDomainHeader } from './shared.tsx'
import type {
  DomainCustomConfig,
  DomainWorkspaceResponse,
  FpmMode,
  LimitValue,
  PhpHandler,
  SiteDenyRule,
  SiteOptions,
  SiteSettingsResponse,
  WorkspacePageProps,
} from './types.ts'
import './messages.ts'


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

/** What the server enforces now, which can differ from the saved limit. */
const QUOTA_UNSUPPORTED = {
  filesystem: 'xpanelDomains.siteSettings.quotaUnsupported.filesystem',
  mount_option: 'xpanelDomains.siteSettings.quotaUnsupported.mount_option',
  tool: 'xpanelDomains.siteSettings.quotaUnsupported.tool',
} as const

function quotaHint(quota: SiteSettingsResponse['quota'], saved: LimitValue, locale: LocaleCode) {
  if (quota.state === 'unsupported') return translate(locale, QUOTA_UNSUPPORTED[quota.reason ?? 'filesystem'])
  if (quota.state !== 'ready') return translate(locale, 'xpanelDomains.siteSettings.quotaUnavailable')
  if ((quota.limitMb ?? 'unlimited') !== saved) return translate(locale, 'xpanelDomains.siteSettings.quotaNotApplied')
  if (quota.usedBytes == null) return translate(locale, 'xpanelDomains.siteSettings.quotaReady')
  return `${translate(locale, 'xpanelDomains.siteSettings.quotaUsed')} \u2068${formatBytes(quota.usedBytes, locale)}\u2069`
}

/**
 * A live form scoped to the selected domain: switching domains shows the new domain's saved
 * values instead of flagging them as a change underneath the previous domain's edits.
 */
function useDomainForm<F extends { readonly domainId: string }>(saved: F | null, initial: F): LiveForm<F> {
  const form = useLiveForm(saved, initial)
  const { discard } = form
  const savedDomainId = saved?.domainId
  const shownDomainId = form.values.domainId
  useEffect(() => {
    if (savedDomainId !== undefined && savedDomainId !== shownDomainId) discard()
  }, [savedDomainId, shownDomainId, discard])
  return form
}

export function SiteSettingsPage(props: WorkspacePageProps) {
  const { page } = props
  const { t, locale } = useI18n()
  const { pageTitle, breadcrumbs } = useDomainHeader(props)
  const { pushToast } = useToast()
  const [searchParams, setSearchParams] = useSearchParams()

  const [actionError, setActionError] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const [resetCustomOpen, setResetCustomOpen] = useState(false)

  const {
    data: workspace,
    loading,
    error: workspaceError,
    reload: loadWorkspace,
  } = useLiveResource((signal) => apiGet<DomainWorkspaceResponse>('/api/domains', { signal }))
  const loadError = workspaceError ? parseApiError(workspaceError, t('states.errorDefaultBody')).message : null

  const requestedId = searchParams.get('domain')
  const selectedDomain = useMemo(
    () => workspace?.domains.find(d => d.id === requestedId) ?? workspace?.domains[0] ?? null,
    [workspace?.domains, requestedId],
  )
  const selectedId = selectedDomain?.id ?? ''

  const {
    data: detailData,
    loading: detailLoading,
    error: detailError,
    reload: reloadDetail,
  } = useLiveResource(
    async (signal) =>
      selectedId
        ? { domainId: selectedId, detail: await apiGet<SiteSettingsResponse>(`/api/domains/${selectedId}/site-settings`, { signal }) }
        : null,
    { deps: [selectedId] },
  )
  const siteDetail = detailData?.domainId === selectedId ? detailData.detail : null
  const shownError = actionError ?? (detailError ? parseApiError(detailError, t('states.errorDefaultBody')).message : null)

  // General & Lifecycle form state
  const revision = workspace?.revision ?? ''
  const home = workspace?.context.home
  const savedGeneral = useMemo(
    () =>
      selectedDomain
        ? {
            domainId: selectedDomain.id,
            revision,
            docRoot: withoutHome(selectedDomain.docRoot, home ?? ''),
            runDirectory: selectedDomain.site?.runDirectory ?? '',
            unlimitedQuota: selectedDomain.pathQuotaMb === 'unlimited',
            pathQuotaMb: typeof selectedDomain.pathQuotaMb === 'number' ? String(selectedDomain.pathQuotaMb) : '1024',
            expiresAt: selectedDomain.expiresAt ? selectedDomain.expiresAt.slice(0, 10) : '',
            recordVisitorLog: selectedDomain.site?.visitorLogOff !== true,
            stoppedMessage: selectedDomain.site?.stoppedMessage ?? '',
          }
        : null,
    [selectedDomain, revision, home],
  )
  const generalForm = useDomainForm(savedGeneral, {
    domainId: '',
    revision: '',
    docRoot: '',
    runDirectory: '',
    unlimitedQuota: true,
    pathQuotaMb: '1024',
    expiresAt: '',
    recordVisitorLog: true,
    stoppedMessage: '',
  })
  const { docRoot, runDirectory, unlimitedQuota, pathQuotaMb, expiresAt, recordVisitorLog, stoppedMessage } = generalForm.values
  const setDocRoot = (value: string) => generalForm.set('docRoot', value)
  const setRunDirectory = (value: string) => generalForm.set('runDirectory', value)
  const setUnlimitedQuota = (value: boolean) => generalForm.set('unlimitedQuota', value)
  const setPathQuotaMb = (value: string) => generalForm.set('pathQuotaMb', value)
  const setExpiresAt = (value: string) => generalForm.set('expiresAt', value)
  const setRecordVisitorLog = (value: boolean) => generalForm.set('recordVisitorLog', value)
  const setStoppedMessage = (value: string) => generalForm.set('stoppedMessage', value)

  // PHP & Isolation form state
  const savedPhp = useMemo(
    () =>
      selectedDomain
        ? {
            domainId: selectedDomain.id,
            revision,
            phpVersion: selectedDomain.php?.version ?? '8.3',
            phpHandler: selectedDomain.php?.handler ?? ('fpm' as PhpHandler),
            fpmMode: selectedDomain.php?.fpm?.mode ?? ('ondemand' as FpmMode),
            fpmMaxChildren: String(selectedDomain.php?.fpm?.maxChildren ?? 4),
            fpmMaxRequests: String(selectedDomain.php?.fpm?.maxRequests ?? 500),
            fpmIdleTimeout: String(selectedDomain.php?.fpm?.processIdleTimeoutSec ?? 10),
            isolated: selectedDomain.site?.isolated === true,
          }
        : null,
    [selectedDomain, revision],
  )
  const phpForm = useDomainForm(savedPhp, {
    domainId: '',
    revision: '',
    phpVersion: '8.3',
    phpHandler: 'fpm' as PhpHandler,
    fpmMode: 'ondemand' as FpmMode,
    fpmMaxChildren: '4',
    fpmMaxRequests: '500',
    fpmIdleTimeout: '10',
    isolated: false,
  })
  const { phpVersion, phpHandler, fpmMode, fpmMaxChildren, fpmMaxRequests, fpmIdleTimeout, isolated } = phpForm.values
  const setPhpVersion = (value: string) => phpForm.set('phpVersion', value)
  const setPhpHandler = (value: PhpHandler) => phpForm.set('phpHandler', value)
  const setFpmMode = (value: FpmMode) => phpForm.set('fpmMode', value)
  const setFpmMaxChildren = (value: string) => phpForm.set('fpmMaxChildren', value)
  const setFpmMaxRequests = (value: string) => phpForm.set('fpmMaxRequests', value)
  const setFpmIdleTimeout = (value: string) => phpForm.set('fpmIdleTimeout', value)
  const setIsolated = (value: boolean) => phpForm.set('isolated', value)

  // Server Directives form state
  const savedDirectives = useMemo(() => {
    if (!selectedId || (detailData?.domainId !== selectedId && !detailError)) return null
    const cfg: DomainCustomConfig | undefined = siteDetail?.customConfigView
    return {
      domainId: selectedId,
      nginxInclude: cfg?.nginxInclude ?? '',
      apacheInclude: cfg?.apacheInclude ?? '',
      userIniText: formatKeyValueLines(cfg?.userIni, ' = '),
      customHeadersText: formatKeyValueLines(cfg?.customHeaders, ': '),
      cacheBypassText: (cfg?.cacheBypassPaths ?? []).join('\n'),
    }
  }, [selectedId, detailData?.domainId, detailError, siteDetail])
  const directivesForm = useDomainForm(savedDirectives, {
    domainId: '',
    nginxInclude: '',
    apacheInclude: '',
    userIniText: '',
    customHeadersText: '',
    cacheBypassText: '',
  })
  const { nginxInclude, apacheInclude, userIniText, customHeadersText, cacheBypassText } = directivesForm.values
  const setNginxInclude = (value: string) => directivesForm.set('nginxInclude', value)
  const setApacheInclude = (value: string) => directivesForm.set('apacheInclude', value)
  const setUserIniText = (value: string) => directivesForm.set('userIniText', value)
  const setCustomHeadersText = (value: string) => directivesForm.set('customHeadersText', value)
  const setCacheBypassText = (value: string) => directivesForm.set('cacheBypassText', value)

  // Traffic & Deny Rules state
  const savedTraffic = useMemo(
    () =>
      selectedDomain
        ? {
            domainId: selectedDomain.id,
            revision,
            siteConnections: selectedDomain.site?.traffic?.siteConnections ? String(selectedDomain.site.traffic.siteConnections) : '',
            ipConnections: selectedDomain.site?.traffic?.ipConnections ? String(selectedDomain.site.traffic.ipConnections) : '',
            rateKb: selectedDomain.site?.traffic?.rateKbPerConnection ? String(selectedDomain.site.traffic.rateKbPerConnection) : '',
            denyRules: selectedDomain.site?.denyRules ?? ([] as readonly SiteDenyRule[]),
          }
        : null,
    [selectedDomain, revision],
  )
  const trafficForm = useDomainForm(savedTraffic, {
    domainId: '',
    revision: '',
    siteConnections: '',
    ipConnections: '',
    rateKb: '',
    denyRules: [] as readonly SiteDenyRule[],
  })
  const { siteConnections, ipConnections, rateKb, denyRules } = trafficForm.values
  const setSiteConnections = (value: string) => trafficForm.set('siteConnections', value)
  const setIpConnections = (value: string) => trafficForm.set('ipConnections', value)
  const setRateKb = (value: string) => trafficForm.set('rateKb', value)
  const setDenyRules = (next: (current: readonly SiteDenyRule[]) => readonly SiteDenyRule[]) =>
    trafficForm.setValues(current => ({ ...current, denyRules: next(current.denyRules) }))
  const [newDenyName, setNewDenyName] = useState('')
  const [newDenyDir, setNewDenyDir] = useState('')
  const [newDenyExt, setNewDenyExt] = useState('')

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
      await apiPut<DomainWorkspaceResponse & SiteSettingsResponse>(
        `/api/domains/${selectedDomain.id}/site-settings`,
        {
          expectedRevision: generalForm.values.revision,
          docRoot: docRoot.trim(),
          expiresAt: expiresAt.trim() ? expiresAt.trim() : null,
          pathQuotaMb: parsedQuota,
          site: sitePatch,
        },
      )
      generalForm.markSaved()
      await Promise.all([loadWorkspace(), reloadDetail()])
      pushToast({ title: t('xpanelDomains.common.saved'), tone: 'ok' })
    } catch (err) {
      const parsed = parseApiError(err, t('xpanelDomains.common.saveFailed'))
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
      await apiPut<DomainWorkspaceResponse>(`/api/domains/${selectedDomain.id}/site-settings`, {
        expectedRevision: workspace.revision,
        suspended: suspend,
      })
      await loadWorkspace()
      pushToast({ title: t('xpanelDomains.common.saved'), tone: 'ok' })
    } catch (err) {
      const parsed = parseApiError(err, t('xpanelDomains.common.saveFailed'))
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
      let latestRevision = phpForm.values.revision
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
        if (res.revision) latestRevision = res.revision
      }

      const isolationChanged = isolated !== (selectedDomain.site?.isolated === true)
      if (isolationChanged) {
        const sitePatch = buildSiteOptionsPatch({
          isolated: isolated ? true : undefined,
          clearIsolated: !isolated,
        })
        await apiPut<DomainWorkspaceResponse>(`/api/domains/${selectedDomain.id}/site-settings`, {
          expectedRevision: latestRevision,
          site: sitePatch,
        })
      }
      phpForm.markSaved()
      await loadWorkspace()
      pushToast({ title: t('xpanelDomains.common.saved'), tone: 'ok' })
    } catch (err) {
      const parsed = parseApiError(err, t('xpanelDomains.common.saveFailed'))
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
      await apiPut<{ config: DomainCustomConfig }>(`/api/domains/${selectedDomain.id}/custom-config`, {
        nginxInclude,
        apacheInclude,
        userIni: parseKeyValueLines(userIniText, '='),
        customHeaders: parseKeyValueLines(customHeadersText, ':'),
        cacheBypassPaths: cacheBypassText.split('\n').map(s => s.trim()).filter(Boolean),
      })
      directivesForm.markSaved()
      await reloadDetail()
      pushToast({ title: t('xpanelDomains.common.saved'), tone: 'ok' })
    } catch (err) {
      const parsed = parseApiError(err, t('xpanelDomains.common.saveFailed'))
      setActionError(parsed.message)
      pushToast({ title: parsed.message, tone: parsed.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setSaving(false)
    }
  }

  const handleResetDirectives = async () => {
    if (!selectedDomain) return
    await apiDelete(`/api/domains/${selectedDomain.id}/custom-config`)
    await reloadDetail()
    pushToast({ title: t('xpanelDomains.common.saved'), tone: 'ok' })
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
      await apiPut<DomainWorkspaceResponse>(`/api/domains/${selectedDomain.id}/site-settings`, {
        expectedRevision: trafficForm.values.revision,
        site: sitePatch,
      })
      trafficForm.markSaved()
      await loadWorkspace()
      pushToast({ title: t('xpanelDomains.common.saved'), tone: 'ok' })
    } catch (err) {
      const parsed = parseApiError(err, t('xpanelDomains.common.saveFailed'))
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
        label: t('xpanelDomains.siteSettings.tabGeneral'),
        content: (
          <div className="space-y-6">
            <Card>
              <CardHeader
                title={t('xpanelDomains.siteSettings.tabGeneral')}
                actions={
                  <StatusBadge
                    tone={selectedDomain.suspended ? 'bad' : 'ok'}
                    label={selectedDomain.suspended ? t('xpanelDomains.common.suspended') : t('xpanelDomains.common.active')}
                  />
                }
              />
              <CardBody>
                <div className="ds-form">
                  <LiveFormNotice form={generalForm} />
                  <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
                    <FolderPathField
                      label={t('xpanelDomains.siteSettings.docRootLabel')}
                      expect="any"
                      value={docRoot}
                      onChange={setDocRoot}
                      home={home}
                      disabled={isAlias || saving}
                    />
                    <Field label={t('xpanelDomains.siteSettings.runDirLabel')} hint={t('xpanelDomains.siteSettings.runDirHint')}>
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
                      label={t('xpanelDomains.siteSettings.pathQuotaLabel')}
                      hint={siteDetail ? quotaHint(siteDetail.quota, selectedDomain.pathQuotaMb, locale) : undefined}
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
                    <Field label={t('xpanelDomains.siteSettings.expiresAtLabel')} hint={t('xpanelDomains.siteSettings.expiresAtHint')}>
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

                  <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
                    <Switch
                      label={t('xpanelDomains.siteSettings.unlimitedQuotaLabel')}
                      checked={unlimitedQuota}
                      onCheckedChange={setUnlimitedQuota}
                      disabled={isAlias || saving || (unlimitedQuota && siteDetail?.quota.state !== 'ready')}
                    />
                    <Switch
                      label={t('xpanelDomains.siteSettings.visitorLogLabel')}
                      description={t('xpanelDomains.siteSettings.visitorLogDesc')}
                      checked={recordVisitorLog}
                      onCheckedChange={setRecordVisitorLog}
                      disabled={isAlias || saving}
                    />
                  </div>

                  <Field label={t('xpanelDomains.siteSettings.stoppedMessageLabel')}>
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
                        {t('xpanelDomains.siteSettings.startSite')}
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
                        {t('xpanelDomains.siteSettings.stopSite')}
                      </Button>
                    )}
                    {stoppedByAdmin && (
                      <span className="text-[13px] leading-[20px] text-warn">
                        {t('xpanelDomains.siteSettings.stoppedByAdminNote')}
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
                    {t('xpanelDomains.siteSettings.saveGeneral')}
                  </Button>
                </div>
              </CardFooter>
            </Card>
          </div>
        ),
      },
      {
        value: 'php',
        label: t('xpanelDomains.siteSettings.tabPhp'),
        content: (
          <Card>
            <CardHeader title={t('xpanelDomains.siteSettings.tabPhp')} />
            <CardBody>
              <div className="ds-form">
                <LiveFormNotice form={phpForm} />
                <div className="grid grid-cols-1 md:grid-cols-3 gap-4">
                  <Field label={t('xpanelDomains.siteSettings.phpVersionLabel')}>
                    {({ id }) => (
                      <Select
                        id={id}
                        value={phpVersion}
                        onValueChange={setPhpVersion}
                        disabled={isAlias || saving}
                        options={phpVersionChoices(locale, workspace?.phpVersions, phpVersion)}
                      />
                    )}
                  </Field>
                  <Field label={t('xpanelDomains.siteSettings.phpHandlerLabel')}>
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
                  <Field label={t('xpanelDomains.siteSettings.fpmModeLabel')}>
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
                  <Field label={t('xpanelDomains.siteSettings.fpmMaxChildrenLabel')}>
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
                  <Field label={t('xpanelDomains.siteSettings.fpmMaxRequestsLabel')}>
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
                  <Field label={t('xpanelDomains.siteSettings.fpmIdleTimeoutLabel')}>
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
                  label={t('xpanelDomains.siteSettings.openBasedirLabel')}
                  description={t('xpanelDomains.siteSettings.openBasedirDesc')}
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
                {t('xpanelDomains.siteSettings.savePhp')}
              </Button>
            </CardFooter>
          </Card>
        ),
      },
      {
        value: 'directives',
        label: t('xpanelDomains.siteSettings.tabDirectives'),
        content: (
          <Card>
            <CardHeader
              title={t('xpanelDomains.siteSettings.tabDirectives')}
              subtitle={t('xpanelDomains.siteSettings.directivesSecurityNote')}
            />
            <CardBody>
              <div className="ds-form">
                <LiveFormNotice form={directivesForm} />
                <div className="grid grid-cols-1 lg:grid-cols-2 gap-4">
                  <TextareaField
                    label={t('xpanelDomains.siteSettings.nginxIncludeLabel')}
                    value={nginxInclude}
                    onChange={setNginxInclude}
                    rows={6}
                    technicalLtr
                    disabled={saving}
                  />
                  <TextareaField
                    label={t('xpanelDomains.siteSettings.apacheIncludeLabel')}
                    value={apacheInclude}
                    onChange={setApacheInclude}
                    rows={6}
                    technicalLtr
                    disabled={saving}
                  />
                </div>
                <div className="grid grid-cols-1 lg:grid-cols-3 gap-4">
                  <TextareaField
                    label={t('xpanelDomains.siteSettings.userIniLabel')}
                    hint={t('xpanelDomains.siteSettings.userIniHint')}
                    value={userIniText}
                    onChange={setUserIniText}
                    rows={4}
                    technicalLtr
                    disabled={saving}
                  />
                  <TextareaField
                    label={t('xpanelDomains.siteSettings.customHeadersLabel')}
                    hint={t('xpanelDomains.siteSettings.customHeadersHint')}
                    value={customHeadersText}
                    onChange={setCustomHeadersText}
                    rows={4}
                    technicalLtr
                    disabled={saving}
                  />
                  <TextareaField
                    label={t('xpanelDomains.siteSettings.cacheBypassLabel')}
                    hint={t('xpanelDomains.siteSettings.cacheBypassHint')}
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
                {t('xpanelDomains.siteSettings.resetDirectives')}
              </Button>
              <Button
                variant="primary"
                loading={saving}
                onClick={() => {
                  void handleSaveDirectives()
                }}
              >
                {t('xpanelDomains.siteSettings.saveDirectives')}
              </Button>
            </CardFooter>
          </Card>
        ),
      },
      {
        value: 'traffic',
        label: t('xpanelDomains.siteSettings.tabTraffic'),
        content: (
          <Card>
            <CardHeader title={t('xpanelDomains.siteSettings.tabTraffic')} />
            <CardBody>
              <div className="space-y-6">
                <LiveFormNotice form={trafficForm} />
                <div className="space-y-4">
                  <h3 className="text-[16px] leading-[24px] font-semibold text-text">
                    {t('xpanelDomains.siteSettings.trafficLimitTitle')}
                  </h3>
                  <div className="grid grid-cols-1 md:grid-cols-3 gap-4">
                    <Field label={t('xpanelDomains.siteSettings.siteConnectionsLabel')}>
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
                    <Field label={t('xpanelDomains.siteSettings.ipConnectionsLabel')}>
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
                    <Field label={t('xpanelDomains.siteSettings.rateKbLabel')}>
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
                  <h3 className="text-[16px] leading-[24px] font-semibold text-text">
                    {t('xpanelDomains.siteSettings.denyRulesTitle')}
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
                            aria-label={`${t('xpanelDomains.common.remove')} ${rule.name}`}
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
                    <Field label={t('xpanelDomains.siteSettings.denyRuleName')}>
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
                    <Field label={t('xpanelDomains.siteSettings.denyRuleDir')}>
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
                    <Field label={t('xpanelDomains.siteSettings.denyRuleExt')}>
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
                        {t('xpanelDomains.siteSettings.addDenyRule')}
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
                {t('xpanelDomains.siteSettings.saveTraffic')}
              </Button>
            </CardFooter>
          </Card>
        ),
      },
    ]
  }, [
    selectedDomain,
    t,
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
    generalForm,
    phpForm,
    directivesForm,
    trafficForm,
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
          onRetry={loadWorkspace}
        />
      ) : loading && !workspace ? (
        <div className="space-y-4">
          <Skeleton heightClass="h-24" />
          <Skeleton heightClass="h-96" />
        </div>
      ) : !selectedDomain ? (
        <Card>
          <EmptyState title={t('states.emptyDefaultTitle')} description={t('xpanelDomains.common.noDomains')} />
        </Card>
      ) : (
        <div className="space-y-6">
          <Card>
            <div className="grid grid-cols-1 md:grid-cols-3 gap-4 items-end">
              <Field label={t('xpanelDomains.common.selectDomain')}>
                {({ id }) => (
                  <Select
                    id={id}
                    value={selectedId}
                    onValueChange={(next) => {
                      setSearchParams({ domain: next }, { replace: true })
                    }}
                    options={(workspace?.domains ?? []).map(d => ({ value: d.id, label: d.name }))}
                  />
                )}
              </Field>
              <div className="space-y-1">
                <span className="text-[12px] leading-[18px] text-muted">{t('xpanelDomains.common.type')}</span>
                <div className="text-[14px] leading-[22px] font-medium text-text">
                  <Bdi>{`${selectedDomain.kind} · ${selectedDomain.siteType}`}</Bdi>
                </div>
              </div>
              <div className="space-y-1">
                <span className="text-[12px] leading-[18px] text-muted">{t('xpanelDomains.common.docRoot')}</span>
                <div className="text-[13px] leading-[22px] font-mono text-text-2 truncate">
                  <Bdi>{selectedDomain.docRoot}</Bdi>
                </div>
              </div>
            </div>
            {isAlias && (
              <p className="mt-4 text-[13px] leading-[20px] text-warn">
                {t('xpanelDomains.siteSettings.aliasReadOnlyNotice')}
              </p>
            )}
          </Card>

          {shownError && <ErrorState title={actionError ? undefined : t('states.errorDefaultTitle')} message={shownError} />}

          {detailLoading ? (
            <Skeleton heightClass="h-80" />
          ) : (
            <Tabs items={tabs} defaultValue="general" />
          )}
        </div>
      )}

      <ConfirmDialog
        reversible={false}
        open={resetCustomOpen}
        onOpenChange={setResetCustomOpen}
        title={t('xpanelDomains.siteSettings.resetDirectives')}
        description={t('xpanelDomains.siteSettings.resetDirectivesDesc')}
        targetLabel={selectedDomain?.name ?? ''}
        destructive
        onConfirm={handleResetDirectives}
      />
    </div>
  )
}
