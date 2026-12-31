import {
  Box,
  Cpu,
  Download,
  Flame,
  Package,
  Play,
  Plus,
  RefreshCw,
  RotateCw,
  Square,
  Trash2,
} from 'lucide-react'
import { useCallback, useEffect, useMemo, useState, type FormEvent } from 'react'
import { apiGet, apiPost, apiPut, apiPatch } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { changedPhpIni, isEnvText, isPhpSizeAbove, parseEnvText, shownPhpIni } from '../../../lib/form-rules.ts'
import { formatBytes, formatMib, formatNumber, toAsciiDigits } from '../../../lib/formatters.ts'
import { containerReasonLabel } from '../../../lib/container-reasons.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import type { LocaleCode } from '../../../lib/types.ts'
import { useJobRun } from '../../../lib/jobs.ts'
import { phpVersionChoices } from '../../../lib/php-versions.ts'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { CodeBlock, Form, useForm } from '../../../components/index.ts'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { EmptyState } from '../../../components/EmptyState.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { FolderPathField } from '../files/FolderPathField.tsx'
import { Input } from '../../../components/Input.tsx'
import { JobProgress, RunningJobs } from '../../../components/ProgressMeter.tsx'
import { LiveFormNotice } from '../../../components/LiveFormNotice.tsx'
import { Select } from '../../../components/Select.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { useWizardReview, Wizard } from '../../../components/Wizard.tsx'
import {
  formatApiError,
  FormattedTime,
  OpsPageShell,
  TechnicalCode,
  useOwnedDomains,
  type WorkspacePageProps,
} from './shared.tsx'
import { reasonLabel, stateLabel } from '../../../lib/state-labels.ts'
import { PerlModules } from './PerlModules.tsx'
import './messages.ts'

// ---------------------------------------------------------------------------
// Shared Runtime View type (/api/account/runtime)
// ---------------------------------------------------------------------------

interface AccountRuntimeView {
  readonly context: { readonly accountId: string; readonly username: string; readonly home: string }
  readonly revision: string
  readonly plan: {
    readonly apps: boolean
    readonly cache: boolean
    readonly containers: boolean
    readonly cacheMaxMb: number
    readonly memoryMb: number | null
    readonly cpuPercent: number | null
    readonly maxProcesses: number | null
    readonly maxApps: number
    readonly maxContainers: number
  }
  readonly host: {
    readonly runtimes: readonly { readonly kind: 'node' | 'python' | 'ruby'; readonly available: boolean; readonly version: string | null; readonly reason: string | null }[]
    readonly cache: readonly { readonly service: 'redis' | 'memcached'; readonly available: boolean; readonly version: string | null; readonly binary: string | null; readonly reason: string | null }[]
    readonly containers: { readonly available: boolean; readonly version: string | null; readonly reason: string | null }
    readonly compression: { readonly available: boolean; readonly reason: string | null }
  }
  readonly domains: readonly { readonly id: string; readonly name: string }[]
  readonly apps: readonly {
    readonly name: string
    readonly runtime: string
    readonly root: string
    readonly startup: string
    readonly domainId: string
    readonly path: string
    readonly env: readonly { readonly name: string; readonly value: string }[]
    readonly enabled: boolean
    readonly state: 'running' | 'starting' | 'stopped' | 'failed' | 'unknown'
    readonly restarts: number | null
    readonly deps: string
    readonly updatedAt: string
  }[]
  readonly cache: readonly {
    readonly service: 'redis' | 'memcached'
    readonly enabled: boolean
    readonly memoryMb: number | null
    readonly socket: string
    readonly state: 'running' | 'starting' | 'stopped' | 'failed' | 'unknown'
    readonly since: string | null
    readonly memoryBytes: number | null
    readonly updatedAt: string | null
  }[]
  readonly imageCleanup: string
  readonly stacks: readonly {
    readonly name: string
    readonly app: string | null
    readonly enabled: boolean
    readonly services: readonly { readonly name: string; readonly image: string; readonly state: string; readonly ports: readonly string[] }[]
  }[]
  readonly compression?: { readonly mode: 'disabled' | 'all' | 'types'; readonly types: readonly string[] } | null
  readonly containers: readonly {
    readonly name: string
    readonly image: string
    readonly envKeys: readonly string[]
    readonly publish: { readonly port: number; readonly containerPort: number; readonly socket: string } | null
    readonly mounts: readonly { readonly source: string; readonly target: string; readonly readOnly: boolean }[]
    readonly enabled: boolean
    readonly state: 'running' | 'starting' | 'stopped' | 'failed' | 'unknown'
    readonly memoryBytes: number | null
    readonly restarts: number | null
    readonly updatedAt: string
  }[]
}

function unitTone(state: string): 'ok' | 'info' | 'warn' | 'bad' | 'neutral' {
  if (state === 'running' || state === 'succeeded') return 'ok'
  if (state === 'starting') return 'info'
  if (state === 'failed') return 'bad'
  if (state === 'stopped') return 'neutral'
  return 'warn'
}

// ---------------------------------------------------------------------------
// 1. PHP (/software/php)
// ---------------------------------------------------------------------------

interface AccountPhpIniView {
  readonly domainId: string
  readonly domainName: string
  readonly version: string
  readonly ini: Readonly<Record<string, string>>
  /** What the site runs with where it has no value of its own. */
  readonly defaults?: Readonly<Record<string, string>>
  /** The server's largest upload to a site, in MiB. */
  readonly clientMaxBodyMb: number
  readonly previewText: string
}

const PHP_INI_KEYS = [
  'memory_limit',
  'upload_max_filesize',
  'post_max_size',
  'max_execution_time',
  'max_input_vars',
  'display_errors',
  'date.timezone',
] as const

const UPLOAD_INI_KEYS: readonly string[] = ['upload_max_filesize', 'post_max_size']

export function PhpPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const { domains, phpVersions, revision, loading: domainsLoading, error: domainsError, reload: reloadDomains } = useOwnedDomains()

  const phpDomains = useMemo(() => domains.filter(d => d.kind !== 'alias' && d.siteType === 'php'), [domains])
  const [domainId, setDomainId] = useState('')
  const [preview, setPreview] = useState<{ readonly domainId: string; readonly text: string } | null>(null)
  const [savingRuntime, setSavingRuntime] = useState(false)
  const [savingIni, setSavingIni] = useState(false)

  useEffect(() => {
    if (!domainId && phpDomains.length > 0) {
      setDomainId(phpDomains[0]!.id)
    }
  }, [phpDomains, domainId])

  const selectedDomain = useMemo(() => phpDomains.find(d => d.id === domainId) ?? null, [phpDomains, domainId])

  const savedRuntime = useMemo(
    () => (selectedDomain?.php ? { phpVersion: selectedDomain.php.version, revision } : null),
    [selectedDomain, revision],
  )
  const runtimeForm = useLiveForm(savedRuntime, { phpVersion: '8.3', revision: null as string | null })
  const { phpVersion } = runtimeForm.values
  const setPhpVersion = (value: string) => runtimeForm.set('phpVersion', value)

  const { data: iniData, loading: iniLoading, error: iniError, reload: loadIni } = useLiveResource(
    async (signal) => {
      if (!domainId) return null
      const res = await apiGet<AccountPhpIniView>(`/api/account/php/ini?domainId=${encodeURIComponent(domainId)}`, { signal })
      return { own: res.ini, defaults: res.defaults, ini: shownPhpIni(res.ini, res.defaults), uploadMb: res.clientMaxBodyMb, previewText: res.previewText }
    },
    { deps: [domainId] },
  )
  const error = iniError ? formatApiError(iniError, t('states.errorDefaultBody')) : null
  const iniForm = useLiveForm(iniData?.ini ?? null, {} as Record<string, string>)
  const iniValues = iniForm.values
  const setIniValues = iniForm.setValues
  const iniToSave = changedPhpIni(iniValues, iniData?.own ?? {}, iniData?.defaults)
  const iniCheck = useForm()
  const uploadMb = iniData?.uploadMb
  const uploadLimit = uploadMb === undefined ? '' : formatMib(uploadMb, locale)
  // A site's own upload size: what bounds it, and what the server would refuse.
  const uploadField = (key: string) => {
    if (uploadMb === undefined || !UPLOAD_INI_KEYS.includes(key)) return {}
    const most = translate(locale, 'xpanelOps.software.uploadUpToServerLimit', { limit: uploadLimit })
    return {
      hint: isPhpSizeAbove(iniData?.ini[key] ?? '', uploadMb)
        ? translate(locale, 'xpanelOps.software.uploadRunsAtServerLimit', { limit: uploadLimit })
        : most,
      problem: isPhpSizeAbove(iniValues[key] ?? '', uploadMb) ? most : null,
    }
  }
  const previewText = preview?.domainId === domainId ? preview.text : (iniData?.previewText ?? '')
  const setPreviewText = (text: string) => setPreview({ domainId, text })

  // Switching domains drops edits made for the previous domain, so the next domain's saved values apply.
  const selectDomain = (id: string) => {
    runtimeForm.discard()
    iniForm.discard()
    setDomainId(id)
  }

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      loading={domainsLoading || (iniLoading && !previewText)}
      error={domainsError ? { message: domainsError } : error}
      onRetry={domainsError ? reloadDomains : loadIni}
    >
      {phpDomains.length === 0 ? (
        <Card>
          <EmptyState
            icon={<Cpu className="size-5" />}
            title={translate(locale, 'xpanelOps.software.noPhpDomainsAvailable')}
            description={translate(locale, 'xpanelOps.software.createSwitchDomainPhpSite')}
          />
        </Card>
      ) : (
        <div className="space-y-6">
          <Card>
            <CardHeader
              title={translate(locale, 'xpanelOps.software.phpVersion')}
              subtitle={selectedDomain ? selectedDomain.name : undefined}
              actions={
                <div className="min-w-[220px]">
                  <Select
                    value={domainId}
                    ariaLabel={translate(locale, 'xpanelOps.software.selectPhpDomain')}
                    options={phpDomains.map(d => ({ value: d.id, label: d.name }))}
                    onValueChange={selectDomain}
                  />
                </div>
              }
            />
            <CardBody className="space-y-4">
              <LiveFormNotice form={runtimeForm} />
              <Form
                className="grid grid-cols-1 sm:grid-cols-3 gap-4 items-end"
                onSubmit={async (e: FormEvent) => {
                  e.preventDefault()
                  if (!selectedDomain || savingRuntime) return
                  setSavingRuntime(true)
                  try {
                    await apiPatch(`/api/domains/${selectedDomain.id}`, {
                      expectedRevision: runtimeForm.values.revision,
                      php: {
                        ...(selectedDomain.php ?? {}),
                        version: phpVersion,
                      },
                    })
                    runtimeForm.markSaved()
                    pushToast({ title: translate(locale, 'xpanelOps.software.phpVersionUpdated'), description: selectedDomain.name, tone: 'ok' })
                    await reloadDomains()
                    await loadIni()
                  } catch (err) {
                    pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                  } finally {
                    setSavingRuntime(false)
                  }
                }}
              >
                <Field label={translate(locale, 'xpanelOps.software.phpVersion')}>
                  {({ id }) => (
                    <Select
                      id={id}
                      value={phpVersion}
                      onValueChange={setPhpVersion}
                      options={phpVersionChoices(locale, phpVersions, phpVersion)}
                    />
                  )}
                </Field>
                <div>
                  <Button type="submit" variant="primary" loading={savingRuntime}>
                    {t('common.apply')}
                  </Button>
                </div>
              </Form>
            </CardBody>
          </Card>

          <Card form={iniCheck}>
            <CardHeader
              title={translate(locale, 'xpanelOps.software.phpIniDirectives')}
              subtitle={translate(locale, 'xpanelOps.software.leaveEmptyInheritServerDefaults')}
            />
            <CardBody className="space-y-6">
              <LiveFormNotice form={iniForm} />
              <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4">
                {PHP_INI_KEYS.map((key) => (
                  <Field key={key} label={key} name={key} {...uploadField(key)}>
                    {({ id }) => (
                      <Input
                        id={id}
                        value={iniValues[key] ?? ''}
                        onChange={(e) => setIniValues(prev => ({ ...prev, [key]: e.target.value }))}
                        technicalLtr
                      />
                    )}
                  </Field>
                ))}
              </div>
              <div className="flex flex-wrap gap-3">
                <Button
                  variant="secondary"
                  loading={savingIni}
                  onClick={async () => {
                    if (!domainId || !iniCheck.check()) return
                    setSavingIni(true)
                    try {
                      const res = await apiPost<AccountPhpIniView>('/api/account/php/ini/preview', { domainId, ini: iniToSave })
                      setPreviewText(res.previewText)
                      pushToast({ title: translate(locale, 'xpanelOps.software.previewUpdated'), tone: 'info' })
                    } catch (err) {
                      if (iniCheck.refuse(err)) return
                      pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                    } finally {
                      setSavingIni(false)
                    }
                  }}
                >
                  {translate(locale, 'xpanelOps.software.previewIni')}
                </Button>
                <Button
                  variant="primary"
                  loading={savingIni}
                  onClick={async () => {
                    if (!domainId || !iniCheck.check()) return
                    setSavingIni(true)
                    try {
                      const res = await apiPost<AccountPhpIniView>('/api/account/php/ini/apply', { domainId, ini: iniToSave })
                      iniForm.markSaved()
                      setPreviewText(res.previewText)
                      pushToast({ title: translate(locale, 'xpanelOps.software.phpIniApplied'), tone: 'ok' })
                      await reloadDomains()
                    } catch (err) {
                      if (iniCheck.refuse(err)) return
                      pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                    } finally {
                      setSavingIni(false)
                    }
                  }}
                >
                  {t('common.apply')}
                </Button>
              </div>
              {previewText && (
                <CodeBlock title={translate(locale, 'xpanelOps.software.iniPreview')} language="INI" code={previewText} />
              )}
            </CardBody>
          </Card>
        </div>
      )}
    </OpsPageShell>
  )
}

// ---------------------------------------------------------------------------
// 2. App catalog & installer (/software/installer)
// ---------------------------------------------------------------------------

interface SwApplicationsView {
  readonly context: { readonly accountId: string; readonly username: string }
  readonly catalog: {
    readonly state: 'read' | 'unavailable'
    readonly reason: string | null
    readonly revision: string | null
    readonly sequence: number | null
    readonly expiresAt: string | null
    readonly applications: readonly { readonly id: string; readonly name: string; readonly versions: readonly string[] }[]
  }
  readonly domains: readonly { readonly id: string; readonly name: string; readonly docRoot: string }[]
  readonly instances: readonly {
    readonly domainId: string
    readonly domain: string
    readonly path: string
    readonly appId: string
    readonly version: string
    readonly previousVersion: string | null
    readonly database: string | null
    readonly updatedAt: string
  }[]
  readonly selected: {
    readonly domainId: string
    readonly path: string
    readonly state: 'read' | 'unavailable'
    readonly reason: string | null
    readonly revision: string | null
    readonly installation: { readonly appId: string; readonly version: string; readonly previousVersion: string | null } | null
    readonly recoveryRequired: boolean | null
    readonly modified: boolean | null
    readonly writesAvailable: boolean
  } | null
}

type InstalledApp = SwApplicationsView['instances'][number]

const installedAt = (app: InstalledApp) => `${app.domain}${app.path ? `/${app.path}` : ''}`

/** What the question before a removal names: the application with its address, and what goes and what stays. */
export function removalOf(locale: LocaleCode, app: InstalledApp) {
  const files = translate(locale, 'xpanelOps.software.applicationFilesDeleted')
  return {
    target: `${app.appId} (${installedAt(app)})`,
    effect: app.database ? `${files} ${translate(locale, 'xpanelOps.software.applicationDatabaseMovesTrash', { database: app.database })}` : files,
  }
}

export function AppInstallerPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const [domainId, setDomainId] = useState('')
  const [subPath, setSubPath] = useState('')
  const [appId, setAppId] = useState('')
  const [version, setVersion] = useState('')
  const [submitting, setSubmitting] = useState(false)
  const [removing, setRemoving] = useState<InstalledApp | null>(null)
  const { data, loading, error: loadError, reload: load } = useLiveResource(
    signal => apiGet<SwApplicationsView>('/api/account/applications', { signal }),
  )
  const error = loadError ? formatApiError(loadError, t('states.errorDefaultBody')) : null

  useEffect(() => {
    if (!data) return
    if (!domainId && data.domains.length > 0) {
      setDomainId(data.domains[0]!.id)
    }
    if (!appId && data.catalog.applications.length > 0) {
      const first = data.catalog.applications[0]!
      setAppId(first.id)
      setVersion(first.versions[0] ?? '')
    }
  }, [data, domainId, appId])

  const { preflightKey, publish, review: checked, refresh } = useWizardReview<NonNullable<SwApplicationsView['selected']>>(
    domainId, subPath.trim(), data?.catalog.revision,
  )
  const run = useJobRun()
  const { follow } = run
  // The request answers once the change is checked; the meter shows how its job goes and why it
  // failed, and the page reads the outcome when it ends.
  const followChange = useCallback((reply: { readonly job: { readonly id: string } }) => {
    void follow(Promise.resolve(reply)).catch(() => {}).finally(() => {
      refresh()
      void load()
    })
  }, [follow, load, refresh])
  const runPreflight = useCallback(async (signal: AbortSignal) => {
    if (!domainId) return { ok: false, message: t('wizard.preflightWarning') }
    const qs = `?domainId=${encodeURIComponent(domainId)}${subPath.trim() ? `&path=${encodeURIComponent(subPath.trim())}` : ''}`
    const view = await apiGet<SwApplicationsView>(`/api/account/applications${qs}`, { signal })
    if (!view.catalog.revision || view.catalog.revision !== data?.catalog.revision ||
        view.selected?.domainId !== domainId || view.selected.path !== subPath.trim()) {
      return { ok: false, message: t('wizard.preflightWarning') }
    }
    publish(signal, view.selected)
    if (!view.selected.writesAvailable || !view.selected.revision) {
      return { ok: false, message: view.selected?.reason ?? t('wizard.preflightWarning') }
    }
    return { ok: true, message: t('wizard.preflightPassed') }
  }, [domainId, subPath, t, publish, data?.catalog.revision])

  const selectedApp = useMemo(() =>
    data?.catalog.applications.find(a => a.id === appId) ?? null,
    [data?.catalog.applications, appId],
  )

  const instanceCols = useMemo<DataTableColumn<InstalledApp>[]>(() => [
    {
      id: 'app',
      header: translate(locale, 'xpanelOps.software.application'),
      cell: r => (
        <div>
          <div className="font-medium text-text">{r.appId}</div>
          <div className="text-[12px] text-muted"><TechnicalCode>{installedAt(r)}</TechnicalCode></div>
        </div>
      ),
      sortValue: r => r.appId,
      mobileRole: 'primary',
    },
    {
      id: 'version',
      header: translate(locale, 'xpanelOps.common.version'),
      cell: r => <StatusBadge tone="ok" label={toAsciiDigits(r.version)} />,
      mobileRole: 'metric',
    },
    {
      id: 'updated',
      header: translate(locale, 'xpanelOps.software.updated'),
      cell: r => <FormattedTime value={r.updatedAt} locale={locale} />,
      sortValue: r => r.updatedAt,
      mobileRole: 'secondary',
    },
  ], [locale])

  // The change is checked against the target as it is now, not as the list last showed it.
  const changeInstance = async (app: InstalledApp, change: { readonly action: string; readonly version?: string }) => {
    const target = await apiGet<SwApplicationsView>(
      `/api/account/applications?domainId=${encodeURIComponent(app.domainId)}${app.path ? `&path=${encodeURIComponent(app.path)}` : ''}`,
    )
    if (!target.selected?.revision || !target.catalog.revision) throw new Error(translate(locale, 'xpanelOps.software.targetRevisionUnavailable'))
    followChange(await apiPost<{ readonly job: { readonly id: string } }>('/api/account/applications/jobs', {
      domainId: app.domainId,
      path: app.path,
      appId: app.appId,
      expectedRevision: target.selected.revision,
      expectedCatalogRevision: target.catalog.revision,
      ...change,
    }))
  }

  const instanceActions: readonly RowAction<InstalledApp>[] = [
    {
      id: 'update',
      action: (r) => {
        const latestVersion = data?.catalog.applications.find(a => a.id === r.appId)?.versions[0]
        return latestVersion && latestVersion !== r.version && (
          <Button
            variant="secondary"
            size="sm"
            onClick={async () => {
              try {
                await changeInstance(r, { action: 'update', version: latestVersion })
              } catch (err) {
                pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
              }
            }}
          >
            {translate(locale, 'xpanelOps.common.update')}
          </Button>
        )
      },
    },
    {
      id: 'delete',
      action: r => <Button variant="danger" size="sm" onClick={() => setRemoving(r)}>{t('common.delete')}</Button>,
    },
  ]

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      capability={data?.catalog.state === 'read' ? 'verified' : 'host-gated'}
      loading={loading && !data}
      error={error}
      onRetry={load}
    >
      {run.job && <JobProgress job={run.job} />}
      <RunningJobs kindPrefix="application." except={run.job?.id} />
      {data && (
        <Tabs
          defaultValue="installed"
          items={[
            {
              value: 'installed',
              label: `${translate(locale, 'xpanelOps.software.installedApps')} (${formatNumber(data.instances.length, locale)})`,
              content: (
                <DataTable
                  rows={data.instances}
                  columns={instanceCols}
                  rowActions={instanceActions}
                  getRowId={r => `${r.domainId}:${r.path}:${r.appId}`}
                  getRowLabel={r => `${r.appId} (${r.domain})`}
                  emptyTitle={translate(locale, 'xpanelOps.software.noApplicationsInstalled')}
                  emptyDescription={translate(locale, 'xpanelOps.software.switchInstallWizardTabDeploy')}
                />
              ),
            },
            {
              value: 'wizard',
              label: translate(locale, 'xpanelOps.software.installWizard'),
              content: data.catalog.state !== 'read' ? (
                <Card>
                  <EmptyState
                    icon={<Package className="size-5" />}
                    title={translate(locale, 'xpanelOps.software.signedApplicationCatalogUnavailable')}
                    description={translate(locale, 'xpanelOps.software.askServerAdministratorImportVerified')}
                  />
                </Card>
              ) : (
                <Wizard
                  steps={[
                    {
                      id: 'app',
                      title: translate(locale, 'xpanelOps.software.chooseApplicationTarget'),
                      validate: () => Boolean(appId && version && domainId),
                      content: (
                        <div className="grid grid-cols-1 gap-4 @min-[50rem]/page:grid-cols-2">
                          <Field label={translate(locale, 'xpanelOps.software.application')} required>
                            {({ id }) => (
                              <Select
                                id={id}
                                value={appId}
                                onValueChange={(nextId) => {
                                  setAppId(nextId)
                                  const found = data.catalog.applications.find(a => a.id === nextId)
                                  setVersion(found?.versions[0] ?? '')
                                }}
                                options={data.catalog.applications.map(a => ({ value: a.id, label: a.name }))}
                              />
                            )}
                          </Field>
                          <Field label={translate(locale, 'xpanelOps.common.version')} required>
                            {({ id }) => (
                              <Select
                                id={id}
                                value={version}
                                onValueChange={setVersion}
                                options={(selectedApp?.versions ?? []).map(v => ({ value: v, label: toAsciiDigits(v) }))}
                              />
                            )}
                          </Field>
                          <Field label={translate(locale, 'xpanelOps.common.domain')} required>
                            {({ id }) => (
                              <Select
                                id={id}
                                value={domainId}
                                onValueChange={setDomainId}
                                options={data.domains.map(d => ({ value: d.id, label: d.name }))}
                              />
                            )}
                          </Field>
                          <FolderPathField
                            label={translate(locale, 'xpanelOps.software.subdirectoryOptional')}
                            value={subPath}
                            onChange={setSubPath}
                            expect="any"
                            siteRoot={data.domains.find(d => d.id === domainId)?.docRoot}
                            placeholder="blog"
                          />
                        </div>
                      ),
                    },
                    {
                      id: 'confirm',
                      title: translate(locale, 'xpanelOps.software.reviewInstall'),
                      content: (
                        <div className="space-y-3 text-[14px] text-text-2">
                          <p>
                            {translate(locale, 'xpanelOps.software.installerVerifiesTargetDirectoryCleanliness')}
                          </p>
                          {checked?.recoveryRequired && (
                            <Button
                              variant="secondary"
                              size="sm"
                              onClick={async () => {
                                setSubmitting(true)
                                try {
                                  await apiPost('/api/account/applications/recover', { domainId, path: subPath.trim() })
                                  pushToast({ title: translate(locale, 'xpanelOps.software.recoveryChecked'), tone: 'ok' })
                                  await load()
                                } catch (error) {
                                  pushToast({ title: formatApiError(error, t('states.errorDefaultBody')).message, tone: 'bad' })
                                } finally {
                                  refresh()
                                  setSubmitting(false)
                                }
                              }}
                              disabled={submitting}
                            >
                              {translate(locale, 'xpanelOps.software.recoverPendingTransaction')}
                            </Button>
                          )}
                        </div>
                      ),
                    },
                  ]}
                  preflightKey={preflightKey}
                  submitDisabled={!checked?.writesAvailable || !checked.revision || !selectedApp?.versions.includes(version)}
                  onPreflight={runPreflight}
                  summaryItems={[
                    { label: translate(locale, 'xpanelOps.software.application'), value: selectedApp?.name ?? '—' },
                    { label: translate(locale, 'xpanelOps.common.version'), value: <Bdi>{toAsciiDigits(version || '—')}</Bdi> },
                    { label: translate(locale, 'xpanelOps.common.path'), value: <Bdi>{subPath.trim() || '/'}</Bdi> },
                  ]}
                  submitLabel={translate(locale, 'xpanelOps.software.installApplication')}
                  submitting={submitting}
                  onSubmit={async () => {
                    if (!domainId || !appId || !version) return
                    setSubmitting(true)
                    try {
                      if (!checked?.writesAvailable || !checked.revision || !data.catalog.revision || !selectedApp?.versions.includes(version)) {
                        throw new Error(translate(locale, 'xpanelOps.software.targetRevisionUnavailable'))
                      }
                      followChange(await apiPost<{ readonly job: { readonly id: string } }>('/api/account/applications/jobs', {
                        domainId,
                        path: subPath.trim(),
                        action: 'install',
                        appId,
                        version,
                        expectedRevision: checked.revision,
                        expectedCatalogRevision: data.catalog.revision,
                      }))
                    } catch (err) {
                      pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                      refresh()
                    } finally {
                      setSubmitting(false)
                    }
                  }}
                />
              ),
            },
          ]}
        />
      )}
      {removing && (
        <ConfirmDialog
          open
          onOpenChange={() => setRemoving(null)}
          reversible={false}
          title={translate(locale, 'xpanelOps.software.removeApplication')}
          description={removalOf(locale, removing).effect}
          targetLabel={removalOf(locale, removing).target}
          confirmLabel={t('common.delete')}
          destructive
          onConfirm={() => changeInstance(removing, { action: 'remove' })}
        />
      )}
    </OpsPageShell>
  )
}

// ---------------------------------------------------------------------------
// 3. Applications (/software/apps)
// ---------------------------------------------------------------------------

export function ApplicationsPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const { data, loading, error: loadError, reload: load } = useLiveResource((signal) =>
    apiGet<AccountRuntimeView>('/api/account/runtime', { signal }),
  )
  const error = loadError ? formatApiError(loadError, t('states.errorDefaultBody')) : null
  const [createOpen, setCreateOpen] = useState(false)
  const [createRevision, setCreateRevision] = useState<string | null>(null)
  const [appName, setAppName] = useState('')
  const [runtime, setRuntime] = useState<'node' | 'python' | 'ruby'>('node')
  const [appDomainId, setAppDomainId] = useState('')
  const [appPath, setAppPath] = useState('/')
  const [appRoot, setAppRoot] = useState('')
  const [appStartup, setAppStartup] = useState('')
  const [appEnv, setAppEnv] = useState('')
  const [submitting, setSubmitting] = useState(false)
  const [logDialog, setLogDialog] = useState<{ readonly name: string; readonly lines: readonly string[] } | null>(null)
  const [removeTarget, setRemoveTarget] = useState<string | null>(null)

  useEffect(() => {
    if (!appDomainId && data && data.domains.length > 0) setAppDomainId(data.domains[0]!.id)
  }, [data, appDomainId])

  const runOp = async (op: string, name: string) => {
    if (!data) return
    try {
      await apiPost('/api/account/runtime', { op, expectedRevision: data.revision, name })
      pushToast({ title: translate(locale, 'xpanelOps.software.operationCompleted'), description: `${name} (${op})`, tone: 'ok' })
      await load()
    } catch (err) {
      pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
    }
  }

  const stats = useMemo<StatItem[]>(() => {
    const running = data?.apps.filter(a => a.state === 'running').length ?? 0
    const runtimes = (data?.host.runtimes ?? []).filter(r => r.available)
    return [
      {
        id: 'apps',
        label: translate(locale, 'xpanelOps.software.applications'),
        value: data ? `${formatNumber(data.apps.length, locale)} / ${formatNumber(data.plan.maxApps, locale)}` : '0',
      },
      {
        id: 'running',
        label: translate(locale, 'xpanelOps.software.running'),
        value: formatNumber(running, locale),
        badge: { tone: running > 0 ? 'ok' : 'neutral', label: running > 0 ? t('common.active') : translate(locale, 'xpanelOps.software.idle') },
      },
      {
        id: 'runtimes',
        label: translate(locale, 'xpanelOps.software.availableRuntimes'),
        value: runtimes.length > 0
          ? <span className="flex flex-wrap gap-2">{runtimes.map(r => <StatusBadge key={r.kind} tone="info" label={r.kind} />)}</span>
          : '—',
      },
      {
        id: 'memory',
        label: translate(locale, 'xpanelOps.software.memoryCap'),
        value: data?.plan.memoryMb ? formatBytes(data.plan.memoryMb * 1024 ** 2, locale) : '—',
      },
    ]
  }, [data, locale, t])

  const columns = useMemo<DataTableColumn<AccountRuntimeView['apps'][number]>[]>(() => [
    {
      id: 'name',
      header: translate(locale, 'xpanelOps.software.application'),
      cell: r => (
        <div>
          <div className="font-medium text-text"><TechnicalCode>{r.name}</TechnicalCode></div>
          <div className="text-[12px] text-muted"><TechnicalCode>{`${r.root} -> ${r.startup}`}</TechnicalCode></div>
        </div>
      ),
      sortValue: r => r.name,
      mobileRole: 'primary',
    },
    {
      id: 'runtime',
      header: translate(locale, 'xpanelOps.software.runtime'),
      cell: r => <StatusBadge tone="info" label={r.runtime.toUpperCase()} />,
      sortValue: r => r.runtime,
      mobileRole: 'secondary',
    },
    {
      id: 'state',
      header: t('common.status'),
      cell: r => <StatusBadge tone={unitTone(r.state)} label={stateLabel(locale, r.state)} />,
      sortValue: r => r.state,
      mobileRole: 'metric',
    },
  ], [locale, t])

  const rowActions: readonly RowAction<AccountRuntimeView['apps'][number]>[] = [
    {
      id: 'restart',
      action: r => r.state === 'running' && (
        <Button variant="secondary" size="sm" leadingIcon={<RotateCw className="size-3.5" />} onClick={() => { void runOp('app.restart', r.name) }}>
          {translate(locale, 'xpanelOps.software.restart')}
        </Button>
      ),
    },
    {
      id: 'power',
      action: r => r.state === 'running' ? (
        <Button variant="secondary" size="sm" leadingIcon={<Square className="size-3.5" />} onClick={() => { void runOp('app.stop', r.name) }}>
          {translate(locale, 'xpanelOps.software.stop')}
        </Button>
      ) : (
        <Button variant="secondary" size="sm" leadingIcon={<Play className="size-3.5" />} onClick={() => { void runOp('app.start', r.name) }}>
          {translate(locale, 'xpanelOps.software.start')}
        </Button>
      ),
    },
    {
      id: 'logs',
      action: r => (
        <Button
          variant="ghost"
          size="sm"
          onClick={async () => {
            try {
              const res = await apiGet<{ lines: readonly string[] }>(`/api/account/runtime/log?target=${encodeURIComponent(`app:${r.name}`)}`)
              setLogDialog({ name: r.name, lines: res.lines })
            } catch (err) {
              pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
            }
          }}
        >
          {translate(locale, 'xpanelOps.software.logs')}
        </Button>
      ),
    },
    {
      id: 'delete',
      action: r => (
        <Button variant="danger" size="sm" iconOnly aria-label={t('common.delete')} onClick={() => setRemoveTarget(r.name)}>
          <Trash2 className="size-3.5" aria-hidden="true" />
        </Button>
      ),
    },
  ]

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      loading={loading && !data}
      error={error}
      onRetry={load}
      primaryAction={{
        label: translate(locale, 'xpanelOps.software.createApplication'),
        icon: <Plus className="size-4" />,
        disabled: !data?.plan.apps,
        onClick: () => {
          setCreateRevision(data?.revision ?? null)
          setCreateOpen(true)
        },
      }}
    >
      {data && (
        <div className="space-y-6">
          <DataTable
            rows={data.apps}
            columns={columns}
            rowActions={rowActions}
            getRowId={r => r.name}
            getRowLabel={r => r.name}
            emptyTitle={translate(locale, 'xpanelOps.software.noRuntimeApplications')}
            emptyDescription={translate(locale, 'xpanelOps.software.deployNodeJsPythonRuby')}
          />
          <StatStrip items={stats} />
        </div>
      )}

      <Dialog open={createOpen} onOpenChange={setCreateOpen} title={translate(locale, 'xpanelOps.software.createApplication')}>
        <Form
          className="ds-form"
          onSubmit={async (e: FormEvent) => {
            e.preventDefault()
            if (!data || !createRevision || submitting) return
            setSubmitting(true)
            try {
              await apiPost('/api/account/runtime', {
                op: 'app.save',
                expectedRevision: createRevision,
                app: {
                  name: appName.trim(),
                  runtime,
                  root: appRoot.trim(),
                  startup: appStartup.trim(),
                  domainId: appDomainId,
                  path: appPath.trim() || '/',
                  env: parseEnvText(appEnv),
                },
              })
              pushToast({ title: translate(locale, 'xpanelOps.software.applicationSaved'), tone: 'ok' })
              setCreateOpen(false)
              setAppName('')
              setAppRoot('')
              setAppStartup('')
              setAppEnv('')
              await load()
            } catch (err) {
              pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
            } finally {
              setSubmitting(false)
            }
          }}
        >
          <Field label={translate(locale, 'xpanelOps.software.applicationName')} required>
            {({ id }) => <Input id={id} value={appName} onChange={(e) => setAppName(e.target.value)} placeholder="web-api" technicalLtr required />}
          </Field>
          <Field label={translate(locale, 'xpanelOps.software.runtime')} required>
            {({ id }) => (
              <Select
                id={id}
                value={runtime}
                onValueChange={(v) => setRuntime(v as typeof runtime)}
                options={[
                  { value: 'node', label: 'Node.js' },
                  { value: 'python', label: 'Python' },
                  { value: 'ruby', label: 'Ruby' },
                ]}
              />
            )}
          </Field>
          <Field label={translate(locale, 'xpanelOps.common.domain')} required>
            {({ id }) => (
              <Select
                id={id}
                value={appDomainId}
                onValueChange={setAppDomainId}
                options={(data?.domains ?? []).map(d => ({ value: d.id, label: d.name }))}
              />
            )}
          </Field>
          <Field label={translate(locale, 'xpanelOps.software.routePath')} required>
            {({ id }) => <Input id={id} value={appPath} onChange={(e) => setAppPath(e.target.value)} placeholder="/" technicalLtr required />}
          </Field>
          <FolderPathField
            label={translate(locale, 'xpanelOps.software.applicationDirectoryRelativeHome')}
            value={appRoot}
            onChange={setAppRoot}
            placeholder="apps/web-api"
            required
          />
          <FolderPathField
            label={translate(locale, 'xpanelOps.software.startupFile')}
            value={appStartup}
            onChange={setAppStartup}
            expect="file"
            siteRoot={appRoot.trim()}
            placeholder="server.js"
            required
          />
          <Field
            label={translate(locale, 'xpanelOps.software.environmentVariables')}
            problem={isEnvText(appEnv) ? null : translate(locale, 'xpanelOps.software.envLineRule')}
          >
            {({ id, describedBy }) => (
              <textarea
                id={id}
                aria-describedby={describedBy}
                dir="ltr"
                rows={3}
                className="ds-input font-mono text-[13px] min-h-[80px] py-2"
                value={appEnv}
                onChange={e => setAppEnv(e.target.value)}
              />
            )}
          </Field>
          <div className="flex justify-end gap-3 pt-2">
            <Button variant="secondary" onClick={() => setCreateOpen(false)} disabled={submitting}>{t('common.cancel')}</Button>
            <Button type="submit" variant="primary" loading={submitting}>{t('common.create')}</Button>
          </div>
        </Form>
      </Dialog>

      <Dialog open={logDialog !== null} onOpenChange={(open) => { if (!open) setLogDialog(null) }} title={logDialog ? `${translate(locale, 'xpanelOps.software.logsTitle')}: ${logDialog.name}` : ''}>
        {logDialog && (
          <CodeBlock
            title={translate(locale, 'xpanelOps.software.logOutput')}
            wrap
            code={logDialog.lines.join('\n')}
            empty={translate(locale, 'xpanelOps.software.noLogOutputYet')}
          />
        )}
      </Dialog>

      <ConfirmDialog
        reversible={false}
        open={removeTarget !== null}
        onOpenChange={(open) => { if (!open) setRemoveTarget(null) }}
        title={translate(locale, 'xpanelOps.software.removeApplication')}
        description={translate(locale, 'xpanelOps.software.applicationStopsLeavesPanelFiles')}
        targetLabel={removeTarget ?? ''}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={async () => {
          if (!removeTarget) return
          await runOp('app.remove', removeTarget)
        }}
      />
    </OpsPageShell>
  )
}

// ---------------------------------------------------------------------------
// 4. Containers (/software/containers)
// ---------------------------------------------------------------------------

interface ContainerMountDraft {
  readonly source: string
  readonly target: string
  readonly readOnly: boolean
}

// The agent accepts at most eight mounts per container.
const MAX_CONTAINER_MOUNTS = 8

export function ContainersPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const { data, loading, error: loadError, reload: load } = useLiveResource((signal) =>
    apiGet<AccountRuntimeView>('/api/account/runtime', { signal }),
  )
  const error = loadError ? formatApiError(loadError, t('states.errorDefaultBody')) : null
  const [runOpen, setRunOpen] = useState(false)
  const [runRevision, setRunRevision] = useState<string | null>(null)
  const [ctrName, setCtrName] = useState('')
  const [ctrImage, setCtrImage] = useState('')
  const [ctrPort, setCtrPort] = useState('')
  const [ctrEnv, setCtrEnv] = useState('')
  const [ctrMounts, setCtrMounts] = useState<readonly ContainerMountDraft[]>([])
  const [submitting, setSubmitting] = useState(false)
  const setMount = (index: number, patch: Partial<ContainerMountDraft>) =>
    setCtrMounts(current => current.map((m, i) => (i === index ? { ...m, ...patch } : m)))
  const [removeTarget, setRemoveTarget] = useState<string | null>(null)

  const ctrOp = async (op: string, name?: string) => {
    if (!data) return
    try {
      await apiPost('/api/account/runtime', { op, expectedRevision: data.revision, ...(name ? { name } : {}) })
      pushToast({ title: translate(locale, 'xpanelOps.software.containerUpdated'), tone: 'ok' })
      await load()
    } catch (err) {
      pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
    }
  }

  const stats = useMemo<StatItem[]>(() => [
    {
      id: 'engine',
      label: translate(locale, 'xpanelOps.software.containerEngine'),
      value: data?.host.containers.available ? (data.host.containers.version ? <Bdi>{toAsciiDigits(data.host.containers.version)}</Bdi> : t('common.active')) : '—',
      badge: data?.host.containers.available ? { tone: 'ok', label: t('common.active') } : { tone: 'warn', label: t('common.unavailable') },
    },
    {
      id: 'count',
      label: translate(locale, 'xpanelOps.software.containers'),
      value: data ? `${formatNumber(data.containers.length, locale)} / ${formatNumber(data.plan.maxContainers, locale)}` : '0',
    },
    {
      id: 'running',
      label: translate(locale, 'xpanelOps.software.running'),
      value: formatNumber(data?.containers.filter(c => c.state === 'running').length ?? 0, locale),
    },
    {
      id: 'stacks',
      label: translate(locale, 'xpanelOps.software.managedStacks'),
      value: formatNumber(data?.stacks.length ?? 0, locale),
    },
  ], [data, locale, t])

  const columns = useMemo<DataTableColumn<AccountRuntimeView['containers'][number]>[]>(() => [
    {
      id: 'name',
      header: translate(locale, 'xpanelOps.software.container'),
      className: 'sm:min-w-32',
      cell: r => (
        <div>
          <div className="font-medium text-text"><TechnicalCode>{r.name}</TechnicalCode></div>
          <div className="text-[12px] text-muted"><TechnicalCode>{r.image}</TechnicalCode></div>
        </div>
      ),
      sortValue: r => r.name,
      mobileRole: 'primary',
    },
    {
      id: 'state',
      header: t('common.status'),
      cell: r => <StatusBadge tone={unitTone(r.state)} label={stateLabel(locale, r.state)} />,
      sortValue: r => r.state,
      mobileRole: 'metric',
    },
    {
      id: 'publish',
      header: translate(locale, 'xpanelOps.software.publishedPort'),
      cell: r => r.publish ? (
        <TechnicalCode>{`127.0.0.1:${toAsciiDigits(String(r.publish.port))} → ${toAsciiDigits(String(r.publish.containerPort))}`}</TechnicalCode>
      ) : '—',
      mobileRole: 'secondary',
    },
    {
      id: 'mounts',
      header: translate(locale, 'xpanelOps.software.mounts'),
      className: 'sm:min-w-40',
      cell: r => r.mounts.length === 0 ? '—' : (
        <ul className="space-y-1">
          {r.mounts.map(m => (
            <li key={m.target} className="text-[12px]">
              <TechnicalCode>{`~/${m.source} → ${m.target}`}</TechnicalCode>
              {m.readOnly ? <span className="ms-2 text-muted">{translate(locale, 'xpanelOps.software.readonly')}</span> : null}
            </li>
          ))}
        </ul>
      ),
      mobileRole: 'secondary',
    },
    {
      id: 'memory',
      header: translate(locale, 'xpanelOps.software.memory'),
      cell: r => r.memoryBytes !== null ? formatBytes(r.memoryBytes, locale, 'iec') : '—',
      numeric: true,
      mobileRole: 'metric',
    },
  ], [locale, t])

  const rowActions: readonly RowAction<AccountRuntimeView['containers'][number]>[] = [
    {
      id: 'restart',
      action: r => r.state === 'running' && (
        <Button variant="secondary" size="sm" onClick={() => { void ctrOp('container.restart', r.name) }}>{translate(locale, 'xpanelOps.software.restart')}</Button>
      ),
    },
    {
      id: 'power',
      action: r => r.state === 'running'
        ? <Button variant="secondary" size="sm" onClick={() => { void ctrOp('container.stop', r.name) }}>{translate(locale, 'xpanelOps.software.stop')}</Button>
        : <Button variant="secondary" size="sm" onClick={() => { void ctrOp('container.start', r.name) }}>{translate(locale, 'xpanelOps.software.start')}</Button>,
    },
    {
      id: 'delete',
      action: r => (
        <Button variant="danger" size="sm" iconOnly aria-label={t('common.delete')} onClick={() => setRemoveTarget(r.name)}>
          <Trash2 className="size-3.5" aria-hidden="true" />
        </Button>
      ),
    },
  ]

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      capability={data?.host.containers.available && data.plan.containers ? 'verified' : 'host-gated'}
      loading={loading && !data}
      error={error}
      onRetry={load}
      primaryAction={{
        label: translate(locale, 'xpanelOps.software.runContainer'),
        icon: <Box className="size-4" />,
        disabled: !data?.host.containers.available || !data?.plan.containers,
        onClick: () => {
          setRunRevision(data?.revision ?? null)
          setRunOpen(true)
        },
      }}
      secondaryActions={[
        {
          id: 'prune',
          label: translate(locale, 'xpanelOps.software.pruneUnusedImages'),
          onSelect: () => { void ctrOp('container.prune') },
        },
      ]}
    >
      {data && (
        <div className="space-y-6">
          <DataTable
            rows={data.containers}
            columns={columns}
            rowActions={rowActions}
            getRowId={r => r.name}
            getRowLabel={r => r.name}
            emptyTitle={translate(locale, 'xpanelOps.software.noRootlessContainers')}
            emptyDescription={(data?.host.containers.available === false && containerReasonLabel(locale, data.host.containers.reason)) || translate(locale, 'xpanelOps.software.runRootlessOciContainerDocker')}
          />
          <StatStrip items={stats} />
        </div>
      )}

      <Dialog open={runOpen} onOpenChange={setRunOpen} title={translate(locale, 'xpanelOps.software.runRootlessContainer')}>
        <Form
          className="ds-form"
          onSubmit={async (e: FormEvent) => {
            e.preventDefault()
            if (!data || !runRevision || submitting) return
            setSubmitting(true)
            try {
              await apiPost('/api/account/runtime', {
                op: 'container.run',
                expectedRevision: runRevision,
                container: {
                  name: ctrName.trim(),
                  image: ctrImage.trim(),
                  env: parseEnvText(ctrEnv),
                  publish: ctrPort.trim() ? { containerPort: Number(ctrPort.trim()) } : null,
                  mounts: ctrMounts.map(m => ({ source: m.source.trim(), target: m.target.trim(), readOnly: m.readOnly })),
                },
              })
              pushToast({ title: translate(locale, 'xpanelOps.software.containerStarted'), tone: 'ok' })
              setRunOpen(false)
              setCtrName('')
              setCtrImage('')
              setCtrPort('')
              setCtrEnv('')
              setCtrMounts([])
              await load()
            } catch (err) {
              pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
            } finally {
              setSubmitting(false)
            }
          }}
        >
          <Field label={translate(locale, 'xpanelOps.software.containerName')} required>
            {({ id }) => <Input id={id} value={ctrName} onChange={(e) => setCtrName(e.target.value)} placeholder="worker-1" technicalLtr required />}
          </Field>
          <Field label={translate(locale, 'xpanelOps.software.imageDockerIoQuayIo')} required>
            {({ id }) => <Input id={id} value={ctrImage} onChange={(e) => setCtrImage(e.target.value)} placeholder="docker.io/library/nginx:alpine" technicalLtr required />}
          </Field>
          <Field
            label={translate(locale, 'xpanelOps.software.containerPortPublish')}
            hint={translate(locale, 'xpanelOps.software.leaveEmptyPublishNothingHost')}
          >
            {({ id, describedBy }) => (
              <Input
                id={id}
                aria-describedby={describedBy}
                value={ctrPort}
                onChange={(e) => setCtrPort(toAsciiDigits(e.target.value).replace(/[^0-9]/g, '').slice(0, 5))}
                inputMode="numeric"
                placeholder="8080"
                technicalLtr
              />
            )}
          </Field>
          <Field
            label={translate(locale, 'xpanelOps.software.environmentVariables')}
            problem={isEnvText(ctrEnv) ? null : translate(locale, 'xpanelOps.software.envLineRule')}
          >
            {({ id, describedBy }) => (
              <textarea
                id={id}
                aria-describedby={describedBy}
                dir="ltr"
                rows={3}
                className="ds-input font-mono text-[13px] min-h-[80px] py-2"
                value={ctrEnv}
                onChange={e => setCtrEnv(e.target.value)}
              />
            )}
          </Field>
          <fieldset className="space-y-4">
            <legend className="text-[13px] font-medium text-text">{translate(locale, 'xpanelOps.software.mounts')}</legend>
            {ctrMounts.map((m, index) => (
              <div key={index} className="grid grid-cols-1 sm:grid-cols-2 gap-4 items-end">
                <FolderPathField
                  label={translate(locale, 'xpanelOps.software.folderUnderContainers')}
                  value={m.source}
                  onChange={source => setMount(index, { source })}
                  expect="any"
                  placeholder="containers/web/html"
                  required
                />
                <Field label={translate(locale, 'xpanelOps.software.pathContainer')} required>
                  {({ id }) => (
                    <Input id={id} value={m.target} onChange={(e) => setMount(index, { target: e.target.value })} placeholder="/usr/share/nginx/html" technicalLtr required />
                  )}
                </Field>
                <Switch
                  checked={m.readOnly}
                  onCheckedChange={(checked) => setMount(index, { readOnly: checked })}
                  label={translate(locale, 'xpanelOps.software.readonlyLabel')}
                />
                <div className="flex justify-end">
                  <Button variant="secondary" size="sm" onClick={() => setCtrMounts(current => current.filter((_, i) => i !== index))}>
                    {translate(locale, 'xpanelOps.software.removeMount')}
                  </Button>
                </div>
              </div>
            ))}
            {ctrMounts.some(m => !m.readOnly) && (
              <p className="text-[13px] text-muted">{translate(locale, 'xpanelOps.software.databaseFolderBackup')}</p>
            )}
            {ctrMounts.length < MAX_CONTAINER_MOUNTS && (
              <Button
                variant="secondary"
                size="sm"
                leadingIcon={<Plus className="size-4" />}
                onClick={() => setCtrMounts(current => [...current, { source: 'containers/', target: '', readOnly: true }])}
              >
                {translate(locale, 'xpanelOps.software.addMount')}
              </Button>
            )}
          </fieldset>
          <div className="flex justify-end gap-3 pt-2">
            <Button variant="secondary" onClick={() => setRunOpen(false)} disabled={submitting}>{t('common.cancel')}</Button>
            <Button type="submit" variant="primary" loading={submitting}>{translate(locale, 'xpanelOps.common.run')}</Button>
          </div>
        </Form>
      </Dialog>

      <ConfirmDialog
        reversible={false}
        open={removeTarget !== null}
        onOpenChange={(open) => { if (!open) setRemoveTarget(null) }}
        title={translate(locale, 'xpanelOps.software.removeContainer')}
        description={translate(locale, 'xpanelOps.software.containerStopsEverythingStoredInside')}
        targetLabel={removeTarget ?? ''}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={async () => {
          if (!removeTarget) return
          await ctrOp('container.remove', removeTarget)
        }}
      />
    </OpsPageShell>
  )
}

// ---------------------------------------------------------------------------
// 5. Redis, Memcached & Edge Cache (/software/cache)
// ---------------------------------------------------------------------------

interface EdgeCacheView {
  readonly enabled: boolean | null
  readonly purgedAt: string | null
  readonly updatedAt: string | null
  readonly revision: string
}

export function CachePage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const [busy, setBusy] = useState(false)

  const { data, loading, error: loadError, reload: load } = useLiveResource(async (signal) => {
    const [rt, edgeRes] = await Promise.allSettled([
      apiGet<AccountRuntimeView>('/api/account/runtime', { signal }),
      apiGet<EdgeCacheView>('/api/account/edge-cache', { signal }),
    ])
    if (rt.status === 'rejected') throw rt.reason
    return {
      rt: rt.value,
      edgeRes: edgeRes.status === 'fulfilled' ? edgeRes.value : null,
      edgeFailure: edgeRes.status === 'rejected' ? (edgeRes.reason as unknown) : null,
    }
  })
  const error = loadError ? formatApiError(loadError, t('states.errorDefaultBody')) : null
  const runtime = data?.rt ?? null
  const edgeCache = data?.edgeRes ?? null
  const edgeError = data?.edgeFailure ? formatApiError(data.edgeFailure, t('states.errorDefaultBody')) : null
  const savedMemMb = useMemo(
    () =>
      runtime
        ? {
            redis: String(runtime.cache.find(c => c.service === 'redis')?.memoryMb ?? Math.min(64, runtime.plan.cacheMaxMb || 64)),
            memcached: String(runtime.cache.find(c => c.service === 'memcached')?.memoryMb ?? Math.min(64, runtime.plan.cacheMaxMb || 64)),
            revision: runtime.revision,
          }
        : null,
    [runtime],
  )
  const memForm = useLiveForm(savedMemMb, { redis: '64', memcached: '64', revision: '' })
  const memMb = memForm.values

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      loading={loading && !runtime}
      error={error}
      onRetry={load}
      primaryAction={{
        label: t('common.refresh'),
        icon: <RefreshCw className="size-4" />,
        onClick: () => { void load() },
      }}
    >
      {runtime && (
        <div className="space-y-6">
          <LiveFormNotice form={memForm} />
          <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
            {runtime.cache.map((item) => {
              const hostInfo = runtime.host.cache.find(h => h.service === item.service)
              return (
                <Card key={item.service}>
                  <CardHeader
                    title={item.service === 'redis' ? 'Redis' : 'Memcached'}
                    subtitle={hostInfo?.version ? `v${toAsciiDigits(hostInfo.version)}` : reasonLabel(locale, hostInfo?.reason)}
                    actions={<StatusBadge tone={unitTone(item.state)} label={stateLabel(locale, item.state)} />}
                  />
                  <CardBody className="ds-form">
                    <div className="text-[13px] text-text-2">
                      {translate(locale, 'xpanelOps.software.unixSocket')}: <TechnicalCode>{item.socket}</TechnicalCode>
                    </div>
                    <div className="text-[13px] text-text-2">
                      {translate(locale, 'xpanelOps.software.currentUsage')}: {item.memoryBytes !== null ? formatBytes(item.memoryBytes, locale, 'iec') : '—'}
                    </div>
                    <Field label={translate(locale, 'xpanelOps.software.memoryLimitMib')}>
                      {({ id }) => (
                        <Input
                          id={id}
                          type="number"
                          min={8}
                          max={runtime.plan.cacheMaxMb}
                          value={memMb[item.service]}
                          onChange={(e) => memForm.set(item.service, e.target.value)}
                          technicalLtr
                        />
                      )}
                    </Field>
                    <div className="flex flex-wrap gap-2">
                      <Button
                        variant="primary"
                        size="sm"
                        disabled={busy || !runtime.plan.cache || !hostInfo?.available}
                        onClick={async () => {
                          setBusy(true)
                          try {
                            await apiPost('/api/account/runtime', {
                              op: 'cache.save',
                              expectedRevision: memMb.revision,
                              service: item.service,
                              enabled: !item.enabled,
                              memoryMb: Number(memMb[item.service]) || 64,
                            })
                            memForm.markSaved()
                            pushToast({ title: translate(locale, 'xpanelOps.software.cacheUpdated'), tone: 'ok' })
                            await load()
                          } catch (err) {
                            pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                          } finally {
                            setBusy(false)
                          }
                        }}
                      >
                        {item.enabled ? translate(locale, 'xpanelOps.software.disable') : translate(locale, 'xpanelOps.software.enable')}
                      </Button>
                      <Button
                        variant="secondary"
                        size="sm"
                        disabled={busy || !item.enabled}
                        leadingIcon={<Flame className="size-3.5" />}
                        onClick={async () => {
                          setBusy(true)
                          try {
                            await apiPost('/api/account/runtime', {
                              op: 'cache.flush',
                              expectedRevision: runtime.revision,
                              service: item.service,
                            })
                            pushToast({ title: translate(locale, 'xpanelOps.software.cacheFlushed'), tone: 'ok' })
                            await load()
                          } catch (err) {
                            pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                          } finally {
                            setBusy(false)
                          }
                        }}
                      >
                        {translate(locale, 'xpanelOps.software.flushKeys')}
                      </Button>
                    </div>
                  </CardBody>
                </Card>
              )
            })}
          </div>

          {edgeError && (
            <ErrorState
              tone="warn"
              title={t('states.partialDataTitle')}
              message={edgeError.message}
              unknownOutcome={edgeError.unknownOutcome}
              onRetry={load}
            />
          )}
          {edgeCache && (
            <Card>
              <CardHeader
                title={translate(locale, 'xpanelOps.software.nginxEdgePageCache')}
                subtitle={edgeCache.purgedAt ? `${translate(locale, 'xpanelOps.software.lastPurged')}: ${toAsciiDigits(edgeCache.purgedAt.slice(0, 10))}` : undefined}
                actions={<StatusBadge tone={edgeCache.enabled ? 'ok' : 'neutral'} label={edgeCache.enabled ? t('common.enabled') : t('common.disabled')} />}
              />
              <CardBody className="flex flex-wrap gap-3">
                <Button
                  variant="primary"
                  size="sm"
                  disabled={busy}
                  onClick={async () => {
                    setBusy(true)
                    try {
                      await apiPost<EdgeCacheView>('/api/account/edge-cache', {
                        expectedRevision: edgeCache.revision,
                        op: edgeCache.enabled ? 'disable' : 'enable',
                      })
                      await load()
                      pushToast({ title: translate(locale, 'xpanelOps.software.edgeCacheUpdated'), tone: 'ok' })
                    } catch (err) {
                      pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                    } finally {
                      setBusy(false)
                    }
                  }}
                >
                  {edgeCache.enabled ? translate(locale, 'xpanelOps.software.disableEdgeCache') : translate(locale, 'xpanelOps.software.enableEdgeCache')}
                </Button>
                <Button
                  variant="secondary"
                  size="sm"
                  disabled={busy}
                  onClick={async () => {
                    setBusy(true)
                    try {
                      await apiPost<EdgeCacheView>('/api/account/edge-cache', {
                        expectedRevision: edgeCache.revision,
                        op: 'purge',
                      })
                      await load()
                      pushToast({ title: translate(locale, 'xpanelOps.software.edgeCachePurged'), tone: 'ok' })
                    } catch (err) {
                      pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                    } finally {
                      setBusy(false)
                    }
                  }}
                >
                  {translate(locale, 'xpanelOps.software.purgeAllCache')}
                </Button>
              </CardBody>
            </Card>
          )}
        </div>
      )}
    </OpsPageShell>
  )
}

// ---------------------------------------------------------------------------
// 6. .htaccess editor (/software/htaccess)
// ---------------------------------------------------------------------------

interface HtaccessView {
  readonly context: { readonly domainId: string; readonly domainName: string; readonly path: string; readonly engine: string }
  readonly document: { readonly exists: boolean; readonly content: string; readonly sizeBytes: number; readonly mtime: string | null; readonly revision: string }
  readonly versions: readonly { readonly id: string; readonly at: string; readonly actor: string; readonly sizeBytes: number; readonly revision: string; readonly state: string; readonly current: boolean; readonly canRestore: boolean }[]
  readonly policy: { readonly valid: boolean; readonly issues: readonly { readonly line: number; readonly code: string; readonly message?: string }[] }
  readonly capabilities: { readonly canValidate: boolean; readonly canSave: boolean; readonly canRestore: boolean; readonly reason: string | null }
  readonly validation?: { readonly valid: boolean; readonly nativeChecked: boolean; readonly issues: readonly { readonly line: number; readonly code: string; readonly message?: string }[] }
}

export function HtaccessPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const { domains, loading: domainsLoading, error: domainsError, reload: reloadDomains } = useOwnedDomains()
  const [domainId, setDomainId] = useState('')
  const [saving, setSaving] = useState(false)
  // A validation result belongs to the read it checked; the next read clears it.
  const [checked, setChecked] = useState<{ readonly base: HtaccessView; readonly validation: HtaccessView['validation'] } | null>(null)

  useEffect(() => {
    if (!domainId && domains.length > 0) setDomainId(domains[0]!.id)
  }, [domains, domainId])

  const { data: view, loading, error: loadError, reload: load } = useLiveResource(
    async (signal) => (domainId ? apiGet<HtaccessView>(`/api/domains/${domainId}/htaccess`, { signal }) : null),
    { deps: [domainId] },
  )
  const error = loadError ? formatApiError(loadError, t('states.errorDefaultBody')) : null
  const validation = view && checked?.base === view ? checked.validation : undefined
  const savedContent = useMemo(
    () => (view ? { content: view.document.content, revision: view.document.revision } : null),
    [view],
  )
  const contentForm = useLiveForm(savedContent, { content: '', revision: '' })
  const { content } = contentForm.values
  const setContent = (value: string) => contentForm.set('content', value)
  const selectDomain = (id: string) => {
    contentForm.discard()
    setDomainId(id)
  }

  const versionCols = useMemo<DataTableColumn<HtaccessView['versions'][number]>[]>(() => [
    {
      id: 'at',
      header: translate(locale, 'xpanelOps.software.timestamp'),
      cell: r => <FormattedTime value={r.at} locale={locale} />,
      sortValue: r => r.at,
      mobileRole: 'primary',
    },
    {
      id: 'state',
      header: t('common.status'),
      cell: r => <StatusBadge tone={r.current ? 'ok' : r.state === 'failed' ? 'bad' : 'neutral'} label={r.current ? translate(locale, 'xpanelOps.software.current') : r.state} />,
      mobileRole: 'metric',
    },
    {
      id: 'size',
      header: translate(locale, 'xpanelOps.common.size'),
      cell: r => formatBytes(r.sizeBytes, locale, 'iec'),
      numeric: true,
      mobileRole: 'secondary',
    },
  ], [locale, t])

  const versionActions: readonly RowAction<HtaccessView['versions'][number]>[] = [
    {
      id: 'restore',
      action: r => (
        <Button
          variant="secondary"
          size="sm"
          disabled={!r.canRestore || saving}
          onClick={async () => {
            if (!view) return
            setSaving(true)
            try {
              const res = await apiPost<HtaccessView>(`/api/domains/${domainId}/htaccess/restore`, {
                versionId: r.id,
                expectedRevision: view.document.revision,
              })
              contentForm.setValues({ content: res.document.content, revision: res.document.revision })
              await load()
              pushToast({ title: translate(locale, 'xpanelOps.software.htaccessRestored'), tone: 'ok' })
            } catch (err) {
              pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
            } finally {
              setSaving(false)
            }
          }}
        >
          {translate(locale, 'xpanelOps.software.restore')}
        </Button>
      ),
    },
  ]

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      capability={view && !view.capabilities.canSave ? 'host-gated' : 'verified'}
      loading={domainsLoading || (loading && !view)}
      error={domainsError ? { message: domainsError } : error}
      onRetry={domainsError ? reloadDomains : load}
    >
      {view && (
        <div data-ds-dashboard="true" className="space-y-6">
          <Card>
            <CardHeader
              title={<TechnicalCode>{view.context.path}</TechnicalCode>}
              subtitle={view.capabilities.reason ?? `${translate(locale, 'xpanelOps.common.engine')}: ${view.context.engine}`}
              actions={
                domains.length > 0 ? (
                  <div className="min-w-[200px]">
                    <Select
                      value={domainId}
                      ariaLabel={translate(locale, 'xpanelOps.common.domain')}
                      options={domains.map(d => ({ value: d.id, label: d.name }))}
                      onValueChange={selectDomain}
                    />
                  </div>
                ) : null
              }
            />
            <CardBody className="space-y-4">
              <LiveFormNotice form={contentForm} />
              <Field label={translate(locale, 'xpanelOps.software.htaccessDirectives64KibMax')}>
                {({ id }) => (
                  <textarea
                    id={id}
                    dir="ltr"
                    rows={12}
                    value={content}
                    onChange={(e) => setContent(e.target.value)}
                    className="ds-input font-mono text-[13px] leading-[20px]"
                  />
                )}
              </Field>
              {validation && !validation.valid && (
                <ErrorState
                  title={translate(locale, 'xpanelOps.software.syntaxPolicyValidationFailed')}
                  message={validation.issues.map(i => `L${i.line}: ${i.code}`).join('; ')}
                />
              )}
              <div className="flex flex-wrap gap-3">
                <Button
                  variant="secondary"
                  loading={saving}
                  disabled={!view.capabilities.canValidate}
                  onClick={async () => {
                    setSaving(true)
                    try {
                      const res = await apiPost<HtaccessView>(`/api/domains/${domainId}/htaccess`, {
                        content,
                        expectedRevision: contentForm.values.revision,
                      })
                      setChecked({ base: view, validation: res.validation })
                      pushToast({
                        title: res.validation?.valid ? translate(locale, 'xpanelOps.software.syntaxValid') : translate(locale, 'xpanelOps.software.validationIssuesFound'),
                        tone: res.validation?.valid ? 'ok' : 'warn',
                      })
                    } catch (err) {
                      pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                    } finally {
                      setSaving(false)
                    }
                  }}
                >
                  {translate(locale, 'xpanelOps.software.validate')}
                </Button>
                <Button
                  variant="primary"
                  loading={saving}
                  disabled={!view.capabilities.canSave}
                  onClick={async () => {
                    setSaving(true)
                    try {
                      await apiPut<HtaccessView>(`/api/domains/${domainId}/htaccess`, {
                        content,
                        expectedRevision: contentForm.values.revision,
                      })
                      contentForm.markSaved()
                      await load()
                      pushToast({ title: translate(locale, 'xpanelOps.software.htaccessSaved'), tone: 'ok' })
                    } catch (err) {
                      pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                    } finally {
                      setSaving(false)
                    }
                  }}
                >
                  {t('common.save')}
                </Button>
              </div>
            </CardBody>
          </Card>

          <DataTable
            rows={view.versions}
            columns={versionCols}
            rowActions={versionActions}
            getRowId={r => r.id}
            getRowLabel={r => r.at}
            searchable={false}
            emptyTitle={translate(locale, 'xpanelOps.software.noSavedHistoryYet')}
          />
        </div>
      )}
    </OpsPageShell>
  )
}

// ---------------------------------------------------------------------------
// 7. Optimize website (/software/optimize)
// ---------------------------------------------------------------------------

interface SwOptimizeView {
  readonly state: 'read' | 'unavailable'
  readonly policy: {
    readonly compression: 'on' | 'off'
    readonly types: readonly string[]
    readonly minLength: number | null
  } | null
  readonly domains: readonly { readonly name: string; readonly redirect: boolean; readonly suspended: boolean }[]
}

const DEFAULT_COMPRESSION_MODE: 'default' | 'disabled' | 'all' | 'types' = 'default'
const DEFAULT_COMPRESSION_TYPES = 'text/html, text/css, application/javascript, application/json'

export function OptimizeWebsitePage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const [saving, setSaving] = useState(false)

  const { data: loaded, loading, error: loadError, reload: load } = useLiveResource(async (signal) => {
    const [opt, rt] = await Promise.allSettled([
      apiGet<SwOptimizeView>('/api/account/optimize', { signal }),
      apiGet<AccountRuntimeView>('/api/account/runtime', { signal }),
    ])
    if (opt.status === 'rejected') throw opt.reason
    return {
      opt: opt.value,
      rt: rt.status === 'fulfilled' ? rt.value : null,
      rtFailure: rt.status === 'rejected' ? (rt.reason as unknown) : null,
    }
  })
  const error = loadError ? formatApiError(loadError, t('states.errorDefaultBody')) : null
  const data = loaded?.opt ?? null
  const rt = loaded?.rt ?? null
  const runtimeError = loaded?.rtFailure ? formatApiError(loaded.rtFailure, t('states.errorDefaultBody')) : null
  const compressionAvailable = rt?.host.compression.available ?? false
  const savedCompression = useMemo(
    () =>
      rt
        ? {
            compMode: rt.compression?.mode ?? DEFAULT_COMPRESSION_MODE,
            compTypes: rt.compression && rt.compression.types.length > 0 ? rt.compression.types.join(', ') : DEFAULT_COMPRESSION_TYPES,
            revision: rt.revision as string | null,
          }
        : null,
    [rt],
  )
  const compressionForm = useLiveForm(savedCompression, {
    compMode: DEFAULT_COMPRESSION_MODE,
    compTypes: DEFAULT_COMPRESSION_TYPES,
    revision: null as string | null,
  })
  const { compMode, compTypes, revision: runtimeRev } = compressionForm.values
  const setCompMode = (value: typeof compMode) => compressionForm.set('compMode', value)
  const setCompTypes = (value: string) => compressionForm.set('compTypes', value)

  const stats = useMemo<StatItem[]>(() => [
    {
      id: 'gzip',
      label: translate(locale, 'xpanelOps.software.serverDefault'),
      value: data?.policy
        ? data.policy.compression === 'on' ? t('common.enabled') : t('common.disabled')
        : '—',
      helper: data && !data.policy
        ? translate(locale, 'xpanelOps.software.serverDefaultNotRead')
        : undefined,
    },
    {
      id: 'min',
      label: translate(locale, 'xpanelOps.software.minLength'),
      value: data?.policy?.minLength !== null && data?.policy?.minLength !== undefined ? formatBytes(data.policy.minLength, locale, 'iec') : '—',
    },
    {
      id: 'types',
      label: translate(locale, 'xpanelOps.software.mimeTypes'),
      value: data?.policy ? formatNumber(data.policy.types.length, locale) : '—',
    },
    {
      id: 'domains',
      label: translate(locale, 'xpanelOps.software.eligibleSites'),
      value: formatNumber(data?.domains.filter(d => !d.suspended && !d.redirect).length ?? 0, locale),
    },
  ], [data, locale])

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      capability={data?.state === 'read' ? 'verified' : 'host-gated'}
      loading={loading && !data}
      error={error}
      onRetry={load}
    >
      {data && (
        <div className="space-y-6">
          <StatStrip items={stats} />
          <Card>
            <CardHeader title={translate(locale, 'xpanelOps.software.compressionConfiguration')} />
            <CardBody>
              {runtimeError ? (
                <ErrorState
                  tone="warn"
                  title={t('states.partialDataTitle')}
                  message={runtimeError.message}
                  unknownOutcome={runtimeError.unknownOutcome}
                  onRetry={load}
                />
              ) : (
                <Form
                  className="ds-form"
                  onSubmit={async (e: FormEvent) => {
                    e.preventDefault()
                    if (!runtimeRev || !compressionAvailable || saving) return
                    setSaving(true)
                    try {
                      const types = compMode === 'types'
                        ? compTypes.split(/[,\s]+/).map(s => s.trim()).filter(Boolean)
                        : []
                      await apiPost('/api/account/runtime', {
                        op: 'compression.save',
                        expectedRevision: runtimeRev,
                        mode: compMode,
                        types,
                      })
                      compressionForm.markSaved()
                      pushToast({ title: translate(locale, 'xpanelOps.software.compressionPolicySaved'), tone: 'ok' })
                      await load()
                    } catch (err) {
                      pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                    } finally {
                      setSaving(false)
                    }
                  }}
                >
                  <LiveFormNotice form={compressionForm} />
                  {runtimeRev && !compressionAvailable && (
                    <p role="note" className="text-sm text-muted">
                      {translate(locale, 'xpanelOps.software.serverDoesNotApplyPersite')}
                    </p>
                  )}
                  <div className="grid grid-cols-1 items-end gap-4 @min-[50rem]/page:grid-cols-4">
                    <Field label={translate(locale, 'xpanelOps.software.compressionMode')} className="@min-[50rem]/page:col-span-2">
                      {({ id }) => (
                        <Select
                          id={id}
                          value={compMode}
                          onValueChange={(v) => setCompMode(v as typeof compMode)}
                          options={[
                            { value: 'default', label: translate(locale, 'xpanelOps.software.serverDefault') },
                            { value: 'all', label: translate(locale, 'xpanelOps.software.compressAllEligibleContent') },
                            { value: 'types', label: translate(locale, 'xpanelOps.software.specificMimeTypes') },
                            { value: 'disabled', label: translate(locale, 'xpanelOps.software.disabled') },
                          ]}
                        />
                      )}
                    </Field>
                    {compMode === 'types' && (
                      <Field label={translate(locale, 'xpanelOps.software.mimeTypesCommaseparated')} className="@min-[50rem]/page:col-span-2">
                        {({ id }) => (
                          <Input id={id} value={compTypes} onChange={(e) => setCompTypes(e.target.value)} technicalLtr />
                        )}
                      </Field>
                    )}
                    <div>
                      <Button type="submit" variant="primary" loading={saving} disabled={!runtimeRev || !compressionAvailable}>
                        {t('common.save')}
                      </Button>
                    </div>
                  </div>
                </Form>
              )}
            </CardBody>
          </Card>
        </div>
      )}
    </OpsPageShell>
  )
}

// ---------------------------------------------------------------------------
// 8. Packages & modules (/software/packages)
// ---------------------------------------------------------------------------

interface AccountPackagesView {
  readonly ecosystem: 'pear'
  readonly library: string
  readonly includeSnippet: string
  readonly phpVersion: string | null
  readonly engine: boolean
  readonly requiredPackage: string | null
  readonly revision: string
  readonly packages: readonly { readonly name: string; readonly version: string }[]
  readonly system: readonly { readonly name: string; readonly version: string | null }[]
  readonly results: readonly { readonly name: string; readonly version: string | null; readonly summary?: string | null }[]
}

export function PackagesPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const [busy, setBusy] = useState(false)
  const [searchQuery, setSearchQuery] = useState('')
  // Search results come from the last search or package operation, not from the page read.
  const [results, setResults] = useState<AccountPackagesView['results'] | null>(null)
  const [removing, setRemoving] = useState<string | null>(null)

  const { data: loaded, loading, error: loadError, reload: load } = useLiveResource((signal) =>
    apiGet<AccountPackagesView>('/api/account/packages', { signal }),
  )
  const error = loadError ? formatApiError(loadError, t('states.errorDefaultBody')) : null
  const data = useMemo(() => (loaded && results ? { ...loaded, results } : loaded), [loaded, results])

  const pkgOp = async (op: 'install' | 'update' | 'reinstall' | 'remove', name: string) => {
    if (!data || busy) return
    setBusy(true)
    try {
      const next = await apiPost<AccountPackagesView>('/api/account/packages', {
        op,
        name,
        expectedRevision: data.revision,
      })
      setResults(next.results)
      await load()
      pushToast({ title: translate(locale, 'xpanelOps.software.packageUpdated'), description: name, tone: 'ok' })
    } catch (err) {
      pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
    } finally {
      setBusy(false)
    }
  }

  const stats = useMemo<StatItem[]>(() => [
    {
      id: 'php',
      label: translate(locale, 'xpanelOps.software.phpVersion'),
      value: data?.phpVersion ? <Bdi>{toAsciiDigits(data.phpVersion)}</Bdi> : '—',
    },
    {
      id: 'engine',
      label: translate(locale, 'xpanelOps.software.pearInstaller'),
      value: data?.engine ? t('common.active') : t('common.unavailable'),
      badge: { tone: data?.engine ? 'ok' : 'warn', label: data?.engine ? t('common.enabled') : t('common.unavailable') },
    },
    {
      id: 'installed',
      label: translate(locale, 'xpanelOps.software.installedPackages'),
      value: formatNumber(data?.packages.length ?? 0, locale),
    },
    {
      id: 'system',
      label: translate(locale, 'xpanelOps.software.systemPackages'),
      value: formatNumber(data?.system.length ?? 0, locale),
    },
  ], [data, locale, t])

  const installedCols = useMemo<DataTableColumn<{ readonly name: string; readonly version: string }>[]>(() => [
    {
      id: 'name',
      header: translate(locale, 'xpanelOps.software.package'),
      cell: r => <TechnicalCode>{r.name}</TechnicalCode>,
      sortValue: r => r.name,
      mobileRole: 'primary',
    },
    {
      id: 'version',
      header: translate(locale, 'xpanelOps.common.version'),
      cell: r => <StatusBadge tone="ok" label={toAsciiDigits(r.version)} />,
      mobileRole: 'metric',
    },
  ], [locale])

  const installedActions: readonly RowAction<{ readonly name: string; readonly version: string }>[] = [
    {
      id: 'update',
      action: r => (
        <Button variant="secondary" size="sm" disabled={busy} onClick={() => { void pkgOp('update', r.name) }}>
          {translate(locale, 'xpanelOps.common.update')}
        </Button>
      ),
    },
    {
      id: 'delete',
      action: r => (
        <Button variant="danger" size="sm" disabled={busy} onClick={() => setRemoving(r.name)}>
          {t('common.delete')}
        </Button>
      ),
    },
  ]

  const searchCols = useMemo<DataTableColumn<AccountPackagesView['results'][number]>[]>(() => [
    {
      id: 'name',
      header: translate(locale, 'xpanelOps.software.availablePackage'),
      cell: r => (
        <div>
          <div className="font-medium text-text"><TechnicalCode>{r.name}</TechnicalCode></div>
          {r.summary && <div className="text-[12px] text-muted">{r.summary}</div>}
        </div>
      ),
      mobileRole: 'primary',
    },
    {
      id: 'version',
      header: translate(locale, 'xpanelOps.common.version'),
      cell: r => <Bdi>{toAsciiDigits(r.version ?? '—')}</Bdi>,
      mobileRole: 'metric',
    },
  ], [locale])

  const searchActions: readonly RowAction<AccountPackagesView['results'][number]>[] = [
    {
      id: 'install',
      action: r => (
        <Button variant="primary" size="sm" disabled={busy || !data?.engine} leadingIcon={<Download className="size-3.5" />} onClick={() => { void pkgOp('install', r.name) }}>
          {translate(locale, 'xpanelOps.common.install')}
        </Button>
      ),
    },
  ]

  const pear = (data: AccountPackagesView) => (
    <div className="space-y-6">
      <StatStrip items={stats} />

      <Card>
        <CardHeader title={translate(locale, 'xpanelOps.software.includePathPearSearch')} />
        <CardBody className="grid grid-cols-1 items-end gap-x-6 gap-y-4 @min-[50rem]/page:grid-cols-2">
          <CodeBlock language="PHP" code={data.includeSnippet} />
          <Form
            className="flex flex-wrap items-end gap-3"
            onSubmit={async (e: FormEvent) => {
              e.preventDefault()
              if (!searchQuery.trim() || busy) return
              setBusy(true)
              try {
                const next = await apiPost<AccountPackagesView>('/api/account/packages', {
                  op: 'search',
                  query: searchQuery.trim(),
                })
                setResults(next.results)
              } catch (err) {
                pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
              } finally {
                setBusy(false)
              }
            }}
          >
            <div className="flex-1 min-w-[220px]">
              <Field label={translate(locale, 'xpanelOps.software.searchPearRepository')}>
                {({ id }) => (
                  <Input id={id} value={searchQuery} onChange={(e) => setSearchQuery(e.target.value)} placeholder="Mail_Mime" technicalLtr />
                )}
              </Field>
            </div>
            <Button type="submit" variant="primary" loading={busy} disabled={!data.engine}>
              {t('common.search')}
            </Button>
          </Form>
        </CardBody>
      </Card>

      {data.results.length > 0 && (
        <DataTable
          rows={data.results}
          columns={searchCols}
          rowActions={searchActions}
          getRowId={r => r.name}
          getRowLabel={r => r.name}
        />
      )}

      <DataTable
        rows={data.packages}
        columns={installedCols}
        rowActions={installedActions}
        getRowId={r => r.name}
        getRowLabel={r => r.name}
        emptyTitle={translate(locale, 'xpanelOps.software.noUserPearPackagesInstalled')}
      />
    </div>
  )

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      capability={data?.engine ? 'verified' : 'host-gated'}
      loading={loading && !data}
      error={error}
      onRetry={load}
    >
      <Tabs
        defaultValue={data ? 'pear' : 'perl'}
        items={[
          { value: 'pear', label: translate(locale, 'xpanelOps.software.phpPackages'), content: data ? pear(data) : null },
          { value: 'perl', label: translate(locale, 'xpanelOps.software.perlModules'), content: <PerlModules /> },
        ]}
      />
      <ConfirmDialog
        reversible
        open={removing !== null}
        onOpenChange={open => { if (!open) setRemoving(null) }}
        title={translate(locale, 'xpanelOps.software.removePackage')}
        description={translate(locale, 'xpanelOps.software.packageRemovedSitesStop')}
        targetLabel={removing ?? ''}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={async () => { if (removing) await pkgOp('remove', removing) }}
      />
    </OpsPageShell>
  )
}
