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
import { formatBytes, formatNumber, toAsciiDigits } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { EmptyState } from '../../../components/EmptyState.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { Select } from '../../../components/Select.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { Wizard } from '../../../components/Wizard.tsx'
import {
  formatApiError,
  FormattedTime,
  OpsPageShell,
  TechnicalCode,
  tr,
  useOwnedDomains,
  type WorkspacePageProps,
} from './shared.tsx'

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
    readonly since: string | null
    readonly restarts: number | null
    readonly health: number | null
    readonly deps: string
    readonly preflight: readonly string[] | null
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
    readonly enabled: boolean
    readonly state: 'running' | 'starting' | 'stopped' | 'failed' | 'unknown'
    readonly since: string | null
    readonly memoryBytes: number | null
    readonly cpuNs: number | null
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
  readonly previewText: string
}

const PHP_VERSIONS = ['7.4', '8.0', '8.1', '8.2', '8.3', '8.4'] as const
const PHP_HANDLERS = ['fpm', 'lsapi', 'cgi'] as const
const PHP_INI_KEYS = [
  'memory_limit',
  'upload_max_filesize',
  'post_max_size',
  'max_execution_time',
  'max_input_vars',
  'display_errors',
  'date.timezone',
] as const

export function PhpPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const { domains, revision, loading: domainsLoading, error: domainsError, reload: reloadDomains } = useOwnedDomains()

  const phpDomains = useMemo(() => domains.filter(d => d.kind !== 'alias' && d.siteType === 'php'), [domains])
  const [domainId, setDomainId] = useState('')
  const [phpVersion, setPhpVersion] = useState('8.3')
  const [phpHandler, setPhpHandler] = useState('fpm')
  const [iniValues, setIniValues] = useState<Record<string, string>>({})
  const [previewText, setPreviewText] = useState('')
  const [iniLoading, setIniLoading] = useState(false)
  const [savingRuntime, setSavingRuntime] = useState(false)
  const [savingIni, setSavingIni] = useState(false)
  const [error, setError] = useState<{ message: string; unknownOutcome?: boolean } | null>(null)

  useEffect(() => {
    if (!domainId && phpDomains.length > 0) {
      setDomainId(phpDomains[0]!.id)
    }
  }, [phpDomains, domainId])

  const selectedDomain = useMemo(() => phpDomains.find(d => d.id === domainId) ?? null, [phpDomains, domainId])

  useEffect(() => {
    if (selectedDomain?.php) {
      setPhpVersion(selectedDomain.php.version)
      setPhpHandler(selectedDomain.php.handler)
    }
  }, [selectedDomain])

  const loadIni = useCallback(async () => {
    if (!domainId) return
    setIniLoading(true)
    setError(null)
    try {
      const res = await apiGet<AccountPhpIniView>(`/api/account/php/ini?domainId=${encodeURIComponent(domainId)}`)
      const next: Record<string, string> = {}
      for (const k of PHP_INI_KEYS) {
        next[k] = res.ini[k] ?? ''
      }
      setIniValues(next)
      setPreviewText(res.previewText)
    } catch (err) {
      setError(formatApiError(err, t('states.errorDefaultBody')))
    } finally {
      setIniLoading(false)
    }
  }, [domainId, t])

  useEffect(() => {
    void loadIni()
  }, [loadIni])

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      loading={domainsLoading || (iniLoading && !previewText)}
      error={domainsError ? { message: domainsError } : error}
      onRetry={() => { if (domainsError) void reloadDomains(); else void loadIni() }}
    >
      {phpDomains.length === 0 ? (
        <Card>
          <EmptyState
            icon={<Cpu className="size-5" />}
            title={tr(locale, 'No PHP domains available', 'لا توجد نطاقات PHP متاحة')}
            description={tr(locale, 'Create or switch a domain to PHP site type to manage PHP versions and INI overrides.', 'أنشئ نطاقًا من نوع PHP لإدارة الإصدارات وإعدادات php.ini.')}
          />
        </Card>
      ) : (
        <div className="space-y-6">
          <Card>
            <CardHeader
              title={tr(locale, 'PHP version & handler', 'إصدار PHP والمعالج')}
              subtitle={selectedDomain ? selectedDomain.name : undefined}
              actions={
                <div className="min-w-[220px]">
                  <Select
                    value={domainId}
                    ariaLabel={tr(locale, 'Select PHP domain', 'اختر نطاق PHP')}
                    options={phpDomains.map(d => ({ value: d.id, label: d.name }))}
                    onValueChange={setDomainId}
                  />
                </div>
              }
            />
            <CardBody>
              <form
                className="grid grid-cols-1 sm:grid-cols-3 gap-4 items-end"
                onSubmit={async (e: FormEvent) => {
                  e.preventDefault()
                  if (!selectedDomain || savingRuntime) return
                  setSavingRuntime(true)
                  try {
                    await apiPatch(`/api/domains/${selectedDomain.id}`, {
                      expectedRevision: revision,
                      php: {
                        ...(selectedDomain.php ?? {}),
                        version: phpVersion,
                        handler: phpHandler,
                      },
                    })
                    pushToast({ title: tr(locale, 'PHP version updated', 'تم تحديث إصدار PHP'), description: selectedDomain.name, tone: 'ok' })
                    await reloadDomains()
                    await loadIni()
                  } catch (err) {
                    pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                  } finally {
                    setSavingRuntime(false)
                  }
                }}
              >
                <Field label={tr(locale, 'PHP version', 'إصدار PHP')}>
                  {({ id }) => (
                    <Select
                      id={id}
                      value={phpVersion}
                      onValueChange={setPhpVersion}
                      options={PHP_VERSIONS.map(v => ({ value: v, label: `PHP ${v}` }))}
                    />
                  )}
                </Field>
                <Field label={tr(locale, 'Handler', 'المعالج')}>
                  {({ id }) => (
                    <Select
                      id={id}
                      value={phpHandler}
                      onValueChange={setPhpHandler}
                      options={PHP_HANDLERS.map(h => ({ value: h, label: h.toUpperCase() }))}
                    />
                  )}
                </Field>
                <div>
                  <Button type="submit" variant="primary" loading={savingRuntime}>
                    {t('common.apply')}
                  </Button>
                </div>
              </form>
            </CardBody>
          </Card>

          <Card>
            <CardHeader
              title={tr(locale, 'PHP INI directives', 'إعدادات php.ini')}
              subtitle={tr(locale, 'Leave empty to inherit server defaults.', 'اترك الحقل فارغًا لوراثة الإعداد الافتراضي للخادم.')}
            />
            <CardBody className="space-y-6">
              <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4">
                {PHP_INI_KEYS.map((key) => (
                  <Field key={key} label={key}>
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
                    if (!domainId) return
                    setSavingIni(true)
                    try {
                      const res = await apiPost<AccountPhpIniView>('/api/account/php/ini/preview', { domainId, ini: iniValues })
                      setPreviewText(res.previewText)
                      pushToast({ title: tr(locale, 'Preview updated', 'تم تحديث المعاينة'), tone: 'info' })
                    } catch (err) {
                      pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                    } finally {
                      setSavingIni(false)
                    }
                  }}
                >
                  {tr(locale, 'Preview INI', 'معاينة INI')}
                </Button>
                <Button
                  variant="primary"
                  loading={savingIni}
                  onClick={async () => {
                    if (!domainId) return
                    setSavingIni(true)
                    try {
                      const res = await apiPost<AccountPhpIniView>('/api/account/php/ini/apply', { domainId, ini: iniValues })
                      setPreviewText(res.previewText)
                      pushToast({ title: tr(locale, 'PHP INI applied', 'تم تطبيق إعدادات PHP INI'), tone: 'ok' })
                      await reloadDomains()
                    } catch (err) {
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
                <pre dir="ltr" className="m-0 rounded-control bg-code text-code-text p-4 font-mono text-[12px] overflow-x-auto">
                  {previewText}
                </pre>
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
  readonly domains: readonly { readonly id: string; readonly name: string }[]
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

export function AppInstallerPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const [data, setData] = useState<SwApplicationsView | null>(null)
  const [domainId, setDomainId] = useState('')
  const [subPath, setSubPath] = useState('')
  const [appId, setAppId] = useState('')
  const [version, setVersion] = useState('')
  const [loading, setLoading] = useState(true)
  const [submitting, setSubmitting] = useState(false)
  const [error, setError] = useState<{ message: string; unknownOutcome?: boolean } | null>(null)

  const load = useCallback(async (nextDomainId?: string, nextPath?: string) => {
    setLoading(true)
    setError(null)
    try {
      const d = nextDomainId ?? domainId
      const p = nextPath ?? subPath
      const qs = d ? `?domainId=${encodeURIComponent(d)}${p.trim() ? `&path=${encodeURIComponent(p.trim())}` : ''}` : ''
      const res = await apiGet<SwApplicationsView>(`/api/account/applications${qs}`)
      setData(res)
      if (!d && res.domains.length > 0) {
        setDomainId(res.domains[0]!.id)
      }
      if (!appId && res.catalog.applications.length > 0) {
        const first = res.catalog.applications[0]!
        setAppId(first.id)
        setVersion(first.versions[0] ?? '')
      }
    } catch (err) {
      setError(formatApiError(err, t('states.errorDefaultBody')))
    } finally {
      setLoading(false)
    }
  }, [appId, domainId, subPath, t])

  useEffect(() => {
    void load('', '')
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  const selectedApp = useMemo(() =>
    data?.catalog.applications.find(a => a.id === appId) ?? null,
    [data?.catalog.applications, appId],
  )

  const instanceCols = useMemo<DataTableColumn<SwApplicationsView['instances'][number]>[]>(() => [
    {
      id: 'app',
      header: tr(locale, 'Application', 'التطبيق'),
      cell: r => (
        <div>
          <div className="font-medium text-text">{r.appId}</div>
          <div className="text-[12px] text-muted"><TechnicalCode>{`${r.domain}${r.path ? `/${r.path}` : ''}`}</TechnicalCode></div>
        </div>
      ),
      sortValue: r => r.appId,
      mobileRole: 'primary',
    },
    {
      id: 'version',
      header: tr(locale, 'Version', 'الإصدار'),
      cell: r => <StatusBadge tone="ok" label={toAsciiDigits(r.version)} />,
      mobileRole: 'metric',
    },
    {
      id: 'updated',
      header: tr(locale, 'Updated', 'آخر تحديث'),
      cell: r => <FormattedTime value={r.updatedAt} locale={locale} />,
      sortValue: r => r.updatedAt,
      mobileRole: 'secondary',
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => {
        const catalogApp = data?.catalog.applications.find(a => a.id === r.appId)
        const latestVersion = catalogApp?.versions[0]
        return (
          <div className="inline-flex flex-wrap gap-2">
            {latestVersion && latestVersion !== r.version && (
              <Button
                variant="secondary"
                size="sm"
                onClick={async () => {
                  try {
                    const targetView = await apiGet<SwApplicationsView>(
                      `/api/account/applications?domainId=${encodeURIComponent(r.domainId)}${r.path ? `&path=${encodeURIComponent(r.path)}` : ''}`,
                    )
                    if (!targetView.selected?.revision || !targetView.catalog.revision) return
                    await apiPost('/api/account/applications/jobs', {
                      domainId: r.domainId,
                      path: r.path,
                      action: 'update',
                      appId: r.appId,
                      version: latestVersion,
                      expectedRevision: targetView.selected.revision,
                      expectedCatalogRevision: targetView.catalog.revision,
                    })
                    pushToast({ title: tr(locale, 'Update job submitted', 'تم إرسال مهمة التحديث'), tone: 'ok' })
                    await load()
                  } catch (err) {
                    pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                  }
                }}
              >
                {tr(locale, 'Update', 'تحديث')}
              </Button>
            )}
            <Button
              variant="danger"
              size="sm"
              onClick={async () => {
                try {
                  const targetView = await apiGet<SwApplicationsView>(
                    `/api/account/applications?domainId=${encodeURIComponent(r.domainId)}${r.path ? `&path=${encodeURIComponent(r.path)}` : ''}`,
                  )
                  if (!targetView.selected?.revision || !targetView.catalog.revision) return
                  await apiPost('/api/account/applications/jobs', {
                    domainId: r.domainId,
                    path: r.path,
                    action: 'remove',
                    appId: r.appId,
                    expectedRevision: targetView.selected.revision,
                    expectedCatalogRevision: targetView.catalog.revision,
                  })
                  pushToast({ title: tr(locale, 'Removal job submitted', 'تم إرسال مهمة الإزالة'), tone: 'ok' })
                  await load()
                } catch (err) {
                  pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                }
              }}
            >
              {t('common.delete')}
            </Button>
          </div>
        )
      },
    },
  ], [data?.catalog.applications, load, locale, pushToast, t])

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      capability={data?.catalog.state === 'read' ? 'verified' : 'host-gated'}
      loading={loading && !data}
      error={error}
      onRetry={() => { void load() }}
    >
      {data && (
        <Tabs
          defaultValue="installed"
          items={[
            {
              value: 'installed',
              label: `${tr(locale, 'Installed apps', 'التطبيقات المثبتة')} (${formatNumber(data.instances.length, locale)})`,
              content: (
                <DataTable
                  rows={data.instances}
                  columns={instanceCols}
                  getRowId={r => `${r.domainId}:${r.path}:${r.appId}`}
                  getRowLabel={r => `${r.appId} (${r.domain})`}
                  emptyTitle={tr(locale, 'No applications installed', 'لا توجد تطبيقات مثبتة')}
                  emptyDescription={tr(locale, 'Switch to the Install wizard tab to deploy an application from the signed catalog.', 'انتقل إلى تبويب معالج التثبيت لنشر تطبيق من الكتالوج الموقّع.')}
                />
              ),
            },
            {
              value: 'wizard',
              label: tr(locale, 'Install wizard', 'معالج التثبيت'),
              content: data.catalog.state !== 'read' ? (
                <Card>
                  <EmptyState
                    icon={<Package className="size-5" />}
                    title={tr(locale, 'Signed application catalog unavailable', 'كتالوج التطبيقات الموقّع غير متاح')}
                    description={tr(locale, 'Ask your server administrator to import a verified application catalog envelope.', 'اطلب من مدير الخادم استيراد كتالوج تطبيقات موقّع.')}
                  />
                </Card>
              ) : (
                <Wizard
                  steps={[
                    {
                      id: 'app',
                      title: tr(locale, 'Choose application & target', 'اختيار التطبيق والوجهة'),
                      validate: () => Boolean(appId && version && domainId),
                      content: (
                        <div className="ds-form">
                          <Field label={tr(locale, 'Application', 'التطبيق')} required>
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
                          <Field label={tr(locale, 'Version', 'الإصدار')} required>
                            {({ id }) => (
                              <Select
                                id={id}
                                value={version}
                                onValueChange={setVersion}
                                options={(selectedApp?.versions ?? []).map(v => ({ value: v, label: toAsciiDigits(v) }))}
                              />
                            )}
                          </Field>
                          <Field label={tr(locale, 'Domain', 'النطاق')} required>
                            {({ id }) => (
                              <Select
                                id={id}
                                value={domainId}
                                onValueChange={(d) => {
                                  setDomainId(d)
                                  void load(d, subPath)
                                }}
                                options={data.domains.map(d => ({ value: d.id, label: d.name }))}
                              />
                            )}
                          </Field>
                          <Field label={tr(locale, 'Subdirectory (optional)', 'مجلد فرعي (اختياري)')}>
                            {({ id }) => (
                              <Input
                                id={id}
                                value={subPath}
                                onChange={(e) => setSubPath(e.target.value)}
                                placeholder="blog"
                                technicalLtr
                              />
                            )}
                          </Field>
                        </div>
                      ),
                    },
                    {
                      id: 'confirm',
                      title: t('wizard.summaryTitle'),
                      content: (
                        <div className="space-y-3 text-[14px] text-text-2">
                          <p className="m-0">
                            {tr(locale, 'The installer verifies target directory cleanliness, creates any required database, and installs signed artifacts atomically.', 'يتحقق المثبّت من جاهزية المجلد المستهدف وينشئ قاعدة البيانات المطلوبة ويثبت الحزم الموقّعة بأمان.')}
                          </p>
                          {data.selected?.recoveryRequired && (
                            <Button
                              variant="secondary"
                              size="sm"
                              onClick={async () => {
                                await apiPost('/api/account/applications/recover', { domainId, path: subPath.trim() })
                                pushToast({ title: tr(locale, 'Recovery checked', 'تم فحص الاسترداد'), tone: 'ok' })
                                await load(domainId, subPath)
                              }}
                            >
                              {tr(locale, 'Recover pending transaction', 'استرداد العملية المعلقة')}
                            </Button>
                          )}
                        </div>
                      ),
                    },
                  ]}
                  preflightKey={`${domainId}:${subPath}`}
                  onPreflight={async () => {
                    if (!domainId) return { ok: false, message: t('wizard.preflightWarning') }
                    const qs = `?domainId=${encodeURIComponent(domainId)}${subPath.trim() ? `&path=${encodeURIComponent(subPath.trim())}` : ''}`
                    const view = await apiGet<SwApplicationsView>(`/api/account/applications${qs}`)
                    setData(view)
                    if (!view.selected?.writesAvailable) {
                      return { ok: false, message: view.selected?.reason ?? t('wizard.preflightWarning') }
                    }
                    return { ok: true, message: t('wizard.preflightPassed') }
                  }}
                  summaryItems={[
                    { label: tr(locale, 'Application', 'التطبيق'), value: selectedApp?.name ?? '—' },
                    { label: tr(locale, 'Version', 'الإصدار'), value: <Bdi>{toAsciiDigits(version || '—')}</Bdi> },
                    { label: tr(locale, 'Path', 'المسار'), value: <Bdi>{subPath.trim() || '/'}</Bdi> },
                  ]}
                  submitLabel={tr(locale, 'Install application', 'تثبيت التطبيق')}
                  submitting={submitting}
                  onSubmit={async () => {
                    if (!domainId || !appId || !version) return
                    setSubmitting(true)
                    try {
                      const qs = `?domainId=${encodeURIComponent(domainId)}${subPath.trim() ? `&path=${encodeURIComponent(subPath.trim())}` : ''}`
                      const fresh = await apiGet<SwApplicationsView>(`/api/account/applications${qs}`)
                      if (!fresh.selected?.revision || !fresh.catalog.revision) {
                        throw new Error(tr(locale, 'Target revision unavailable', 'مراجعة الهدف غير متاحة'))
                      }
                      await apiPost('/api/account/applications/jobs', {
                        domainId,
                        path: subPath.trim(),
                        action: 'install',
                        appId,
                        version,
                        expectedRevision: fresh.selected.revision,
                        expectedCatalogRevision: fresh.catalog.revision,
                      })
                      pushToast({ title: tr(locale, 'Installation started', 'تم بدء التثبيت'), tone: 'ok' })
                      await load()
                    } catch (err) {
                      pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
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
    </OpsPageShell>
  )
}

// ---------------------------------------------------------------------------
// 3. Applications (/software/apps)
// ---------------------------------------------------------------------------

export function ApplicationsPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const [data, setData] = useState<AccountRuntimeView | null>(null)
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<{ message: string; unknownOutcome?: boolean } | null>(null)
  const [createOpen, setCreateOpen] = useState(false)
  const [appName, setAppName] = useState('')
  const [runtime, setRuntime] = useState<'node' | 'python' | 'ruby'>('node')
  const [appDomainId, setAppDomainId] = useState('')
  const [appPath, setAppPath] = useState('/')
  const [appRoot, setAppRoot] = useState('')
  const [appStartup, setAppStartup] = useState('')
  const [submitting, setSubmitting] = useState(false)
  const [logDialog, setLogDialog] = useState<{ readonly name: string; readonly lines: readonly string[] } | null>(null)
  const [removeTarget, setRemoveTarget] = useState<string | null>(null)

  const load = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const res = await apiGet<AccountRuntimeView>('/api/account/runtime')
      setData(res)
      if (!appDomainId && res.domains.length > 0) setAppDomainId(res.domains[0]!.id)
    } catch (err) {
      setError(formatApiError(err, t('states.errorDefaultBody')))
    } finally {
      setLoading(false)
    }
  }, [appDomainId, t])

  useEffect(() => {
    void load()
  }, [load])

  const runOp = async (op: string, name: string) => {
    if (!data) return
    try {
      await apiPost('/api/account/runtime', { op, expectedRevision: data.revision, name })
      pushToast({ title: tr(locale, 'Operation completed', 'تم تنفيذ العملية'), description: `${name} (${op})`, tone: 'ok' })
      await load()
    } catch (err) {
      pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
    }
  }

  const stats = useMemo<StatItem[]>(() => {
    const running = data?.apps.filter(a => a.state === 'running').length ?? 0
    const avail = (data?.host.runtimes ?? []).filter(r => r.available).map(r => r.kind).join(', ')
    return [
      {
        id: 'apps',
        label: tr(locale, 'Applications', 'التطبيقات'),
        value: data ? `${formatNumber(data.apps.length, locale)} / ${formatNumber(data.plan.maxApps, locale)}` : '0',
      },
      {
        id: 'running',
        label: tr(locale, 'Running', 'قيد التشغيل'),
        value: formatNumber(running, locale),
        badge: { tone: running > 0 ? 'ok' : 'neutral', label: running > 0 ? t('common.active') : tr(locale, 'Idle', 'خامل') },
      },
      {
        id: 'runtimes',
        label: tr(locale, 'Available runtimes', 'البيئات المتاحة'),
        value: avail || '—',
      },
      {
        id: 'memory',
        label: tr(locale, 'Memory cap', 'حد الذاكرة'),
        value: data?.plan.memoryMb ? `${formatNumber(data.plan.memoryMb, locale)} MiB` : '—',
      },
    ]
  }, [data, locale, t])

  const columns = useMemo<DataTableColumn<AccountRuntimeView['apps'][number]>[]>(() => [
    {
      id: 'name',
      header: tr(locale, 'Application', 'التطبيق'),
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
      header: tr(locale, 'Runtime', 'البيئة'),
      cell: r => <StatusBadge tone="info" label={r.runtime.toUpperCase()} />,
      sortValue: r => r.runtime,
      mobileRole: 'secondary',
    },
    {
      id: 'state',
      header: t('common.status'),
      cell: r => <StatusBadge tone={unitTone(r.state)} label={r.state} />,
      sortValue: r => r.state,
      mobileRole: 'metric',
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <div className="inline-flex flex-wrap justify-end gap-2">
          {r.state === 'running' ? (
            <>
              <Button variant="secondary" size="sm" leadingIcon={<RotateCw className="size-3.5" />} onClick={() => { void runOp('app.restart', r.name) }}>
                {tr(locale, 'Restart', 'إعادة تشغيل')}
              </Button>
              <Button variant="secondary" size="sm" leadingIcon={<Square className="size-3.5" />} onClick={() => { void runOp('app.stop', r.name) }}>
                {tr(locale, 'Stop', 'إيقاف')}
              </Button>
            </>
          ) : (
            <Button variant="secondary" size="sm" leadingIcon={<Play className="size-3.5" />} onClick={() => { void runOp('app.start', r.name) }}>
              {tr(locale, 'Start', 'تشغيل')}
            </Button>
          )}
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
            {tr(locale, 'Logs', 'السجل')}
          </Button>
          <Button variant="danger" size="sm" iconOnly aria-label={t('common.delete')} onClick={() => setRemoveTarget(r.name)}>
            <Trash2 className="size-3.5" aria-hidden="true" />
          </Button>
        </div>
      ),
    },
  ], [data, locale, pushToast, t])

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      loading={loading && !data}
      error={error}
      onRetry={() => { void load() }}
      primaryAction={{
        label: tr(locale, 'Create application', 'إنشاء تطبيق'),
        icon: <Plus className="size-4" />,
        disabled: !data?.plan.apps,
        onClick: () => setCreateOpen(true),
      }}
    >
      {data && (
        <div className="space-y-6">
          <StatStrip items={stats} />
          <DataTable
            rows={data.apps}
            columns={columns}
            getRowId={r => r.name}
            getRowLabel={r => r.name}
            emptyTitle={tr(locale, 'No runtime applications', 'لا توجد تطبيقات وقت تشغيل')}
            emptyDescription={tr(locale, 'Deploy a Node.js, Python, or Ruby service under your account slice.', 'انشر خدمة Node.js أو Python أو Ruby ضمن موارد حسابك.')}
          />
        </div>
      )}

      <Dialog open={createOpen} onOpenChange={setCreateOpen} title={tr(locale, 'Create application', 'إنشاء تطبيق')}>
        <form
          className="ds-form"
          onSubmit={async (e: FormEvent) => {
            e.preventDefault()
            if (!data || submitting) return
            setSubmitting(true)
            try {
              await apiPost('/api/account/runtime', {
                op: 'app.save',
                expectedRevision: data.revision,
                app: {
                  name: appName.trim(),
                  runtime,
                  root: appRoot.trim(),
                  startup: appStartup.trim(),
                  domainId: appDomainId,
                  path: appPath.trim() || '/',
                  env: {},
                },
              })
              pushToast({ title: tr(locale, 'Application saved', 'تم حفظ التطبيق'), tone: 'ok' })
              setCreateOpen(false)
              setAppName('')
              setAppRoot('')
              setAppStartup('')
              await load()
            } catch (err) {
              pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
            } finally {
              setSubmitting(false)
            }
          }}
        >
          <Field label={tr(locale, 'Application name', 'اسم التطبيق')} required>
            {({ id }) => <Input id={id} value={appName} onChange={(e) => setAppName(e.target.value)} placeholder="web-api" technicalLtr required />}
          </Field>
          <Field label={tr(locale, 'Runtime', 'البيئة')} required>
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
          <Field label={tr(locale, 'Domain', 'النطاق')} required>
            {({ id }) => (
              <Select
                id={id}
                value={appDomainId}
                onValueChange={setAppDomainId}
                options={(data?.domains ?? []).map(d => ({ value: d.id, label: d.name }))}
              />
            )}
          </Field>
          <Field label={tr(locale, 'Route path', 'مسار التوجيه')} required>
            {({ id }) => <Input id={id} value={appPath} onChange={(e) => setAppPath(e.target.value)} placeholder="/" technicalLtr required />}
          </Field>
          <Field label={tr(locale, 'Application directory (relative to home)', 'مجلد التطبيق (نسبي للمجلد الرئيسي)')} required>
            {({ id }) => <Input id={id} value={appRoot} onChange={(e) => setAppRoot(e.target.value)} placeholder="apps/web-api" technicalLtr required />}
          </Field>
          <Field label={tr(locale, 'Startup file', 'ملف التشغيل')} required>
            {({ id }) => <Input id={id} value={appStartup} onChange={(e) => setAppStartup(e.target.value)} placeholder="server.js" technicalLtr required />}
          </Field>
          <div className="flex justify-end gap-3 pt-2">
            <Button variant="secondary" onClick={() => setCreateOpen(false)} disabled={submitting}>{t('common.cancel')}</Button>
            <Button type="submit" variant="primary" loading={submitting}>{t('common.create')}</Button>
          </div>
        </form>
      </Dialog>

      <Dialog open={logDialog !== null} onOpenChange={(open) => { if (!open) setLogDialog(null) }} title={logDialog ? `${tr(locale, 'Logs', 'السجلات')}: ${logDialog.name}` : ''}>
        {logDialog && (
          <pre dir="ltr" className="m-0 rounded-control bg-code text-code-text p-4 font-mono text-[12px] overflow-x-auto max-h-80">
            {logDialog.lines.length ? logDialog.lines.join('\n') : tr(locale, 'No log output yet.', 'لا توجد مخرجات سجل بعد.')}
          </pre>
        )}
      </Dialog>

      <ConfirmDialog
        open={removeTarget !== null}
        onOpenChange={(open) => { if (!open) setRemoveTarget(null) }}
        title={tr(locale, 'Remove application', 'إزالة التطبيق')}
        description={tr(locale, 'Stop and unregister this application service.', 'إيقاف وإلغاء تسجيل خدمة هذا التطبيق.')}
        targetLabel={removeTarget ?? undefined}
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

export function ContainersPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const [data, setData] = useState<AccountRuntimeView | null>(null)
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<{ message: string; unknownOutcome?: boolean } | null>(null)
  const [runOpen, setRunOpen] = useState(false)
  const [ctrName, setCtrName] = useState('')
  const [ctrImage, setCtrImage] = useState('')
  const [submitting, setSubmitting] = useState(false)
  const [removeTarget, setRemoveTarget] = useState<string | null>(null)

  const load = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      setData(await apiGet<AccountRuntimeView>('/api/account/runtime'))
    } catch (err) {
      setError(formatApiError(err, t('states.errorDefaultBody')))
    } finally {
      setLoading(false)
    }
  }, [t])

  useEffect(() => {
    void load()
  }, [load])

  const ctrOp = async (op: string, name?: string) => {
    if (!data) return
    try {
      await apiPost('/api/account/runtime', { op, expectedRevision: data.revision, ...(name ? { name } : {}) })
      pushToast({ title: tr(locale, 'Container updated', 'تم تحديث الحاوية'), tone: 'ok' })
      await load()
    } catch (err) {
      pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
    }
  }

  const stats = useMemo<StatItem[]>(() => [
    {
      id: 'engine',
      label: tr(locale, 'Container engine', 'محرك الحاويات'),
      value: data?.host.containers.available ? (data.host.containers.version ? <Bdi>{toAsciiDigits(data.host.containers.version)}</Bdi> : t('common.active')) : t('common.unavailable'),
      badge: { tone: data?.host.containers.available ? 'ok' : 'warn', label: data?.host.containers.reason ?? t('common.active') },
    },
    {
      id: 'count',
      label: tr(locale, 'Containers', 'الحاويات'),
      value: data ? `${formatNumber(data.containers.length, locale)} / ${formatNumber(data.plan.maxContainers, locale)}` : '0',
    },
    {
      id: 'running',
      label: tr(locale, 'Running', 'قيد التشغيل'),
      value: formatNumber(data?.containers.filter(c => c.state === 'running').length ?? 0, locale),
    },
    {
      id: 'stacks',
      label: tr(locale, 'Managed stacks', 'المجموعات المدارة'),
      value: formatNumber(data?.stacks.length ?? 0, locale),
    },
  ], [data, locale, t])

  const columns = useMemo<DataTableColumn<AccountRuntimeView['containers'][number]>[]>(() => [
    {
      id: 'name',
      header: tr(locale, 'Container', 'الحاوية'),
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
      cell: r => <StatusBadge tone={unitTone(r.state)} label={r.state} />,
      sortValue: r => r.state,
      mobileRole: 'metric',
    },
    {
      id: 'memory',
      header: tr(locale, 'Memory', 'الذاكرة'),
      cell: r => r.memoryBytes !== null ? formatBytes(r.memoryBytes, locale, 'iec') : '—',
      numeric: true,
      mobileRole: 'secondary',
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <div className="inline-flex flex-wrap justify-end gap-2">
          {r.state === 'running' ? (
            <>
              <Button variant="secondary" size="sm" onClick={() => { void ctrOp('container.restart', r.name) }}>{tr(locale, 'Restart', 'إعادة تشغيل')}</Button>
              <Button variant="secondary" size="sm" onClick={() => { void ctrOp('container.stop', r.name) }}>{tr(locale, 'Stop', 'إيقاف')}</Button>
            </>
          ) : (
            <Button variant="secondary" size="sm" onClick={() => { void ctrOp('container.start', r.name) }}>{tr(locale, 'Start', 'تشغيل')}</Button>
          )}
          <Button variant="danger" size="sm" iconOnly aria-label={t('common.delete')} onClick={() => setRemoveTarget(r.name)}>
            <Trash2 className="size-3.5" aria-hidden="true" />
          </Button>
        </div>
      ),
    },
  ], [data, locale, t])

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      capability={data?.host.containers.available && data.plan.containers ? 'verified' : 'host-gated'}
      loading={loading && !data}
      error={error}
      onRetry={() => { void load() }}
      primaryAction={{
        label: tr(locale, 'Run container', 'تشغيل حاوية'),
        icon: <Box className="size-4" />,
        disabled: !data?.host.containers.available || !data?.plan.containers,
        onClick: () => setRunOpen(true),
      }}
      secondaryActions={[
        {
          id: 'prune',
          label: tr(locale, 'Prune unused images', 'تنظيف الصور غير المستخدمة'),
          onSelect: () => { void ctrOp('container.prune') },
        },
      ]}
    >
      {data && (
        <div className="space-y-6">
          <StatStrip items={stats} />
          <DataTable
            rows={data.containers}
            columns={columns}
            getRowId={r => r.name}
            getRowLabel={r => r.name}
            emptyTitle={tr(locale, 'No rootless containers', 'لا توجد حاويات')}
            emptyDescription={tr(locale, 'Run a rootless OCI container from docker.io, quay.io, or ghcr.io.', 'شغّل حاوية OCI معزولة من docker.io أو quay.io أو ghcr.io.')}
          />
        </div>
      )}

      <Dialog open={runOpen} onOpenChange={setRunOpen} title={tr(locale, 'Run rootless container', 'تشغيل حاوية')}>
        <form
          className="ds-form"
          onSubmit={async (e: FormEvent) => {
            e.preventDefault()
            if (!data || submitting) return
            setSubmitting(true)
            try {
              await apiPost('/api/account/runtime', {
                op: 'container.run',
                expectedRevision: data.revision,
                container: { name: ctrName.trim(), image: ctrImage.trim(), env: {} },
              })
              pushToast({ title: tr(locale, 'Container started', 'تم تشغيل الحاوية'), tone: 'ok' })
              setRunOpen(false)
              setCtrName('')
              setCtrImage('')
              await load()
            } catch (err) {
              pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
            } finally {
              setSubmitting(false)
            }
          }}
        >
          <Field label={tr(locale, 'Container name', 'اسم الحاوية')} required>
            {({ id }) => <Input id={id} value={ctrName} onChange={(e) => setCtrName(e.target.value)} placeholder="worker-1" technicalLtr required />}
          </Field>
          <Field label={tr(locale, 'Image (docker.io / quay.io / ghcr.io)', 'الصورة (docker.io / quay.io / ghcr.io)')} required>
            {({ id }) => <Input id={id} value={ctrImage} onChange={(e) => setCtrImage(e.target.value)} placeholder="docker.io/library/nginx:alpine" technicalLtr required />}
          </Field>
          <div className="flex justify-end gap-3 pt-2">
            <Button variant="secondary" onClick={() => setRunOpen(false)} disabled={submitting}>{t('common.cancel')}</Button>
            <Button type="submit" variant="primary" loading={submitting}>{tr(locale, 'Run', 'تشغيل')}</Button>
          </div>
        </form>
      </Dialog>

      <ConfirmDialog
        open={removeTarget !== null}
        onOpenChange={(open) => { if (!open) setRemoveTarget(null) }}
        title={tr(locale, 'Remove container', 'حذف الحاوية')}
        description={tr(locale, 'Stop and delete this rootless container.', 'إيقاف وحذف هذه الحاوية.')}
        targetLabel={removeTarget ?? undefined}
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
  const [runtime, setRuntime] = useState<AccountRuntimeView | null>(null)
  const [edgeCache, setEdgeCache] = useState<EdgeCacheView | null>(null)
  const [memMb, setMemMb] = useState<Record<'redis' | 'memcached', string>>({ redis: '64', memcached: '64' })
  const [loading, setLoading] = useState(true)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<{ message: string; unknownOutcome?: boolean } | null>(null)

  const load = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const [rt, edgeRes] = await Promise.all([
        apiGet<AccountRuntimeView>('/api/account/runtime'),
        apiGet<EdgeCacheView>('/api/account/edge-cache').catch(() => null),
      ])
      setRuntime(rt)
      setEdgeCache(edgeRes)
      setMemMb({
        redis: String(rt.cache.find(c => c.service === 'redis')?.memoryMb ?? Math.min(64, rt.plan.cacheMaxMb || 64)),
        memcached: String(rt.cache.find(c => c.service === 'memcached')?.memoryMb ?? Math.min(64, rt.plan.cacheMaxMb || 64)),
      })
    } catch (err) {
      setError(formatApiError(err, t('states.errorDefaultBody')))
    } finally {
      setLoading(false)
    }
  }, [t])

  useEffect(() => {
    void load()
  }, [load])

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      loading={loading && !runtime}
      error={error}
      onRetry={() => { void load() }}
      primaryAction={{
        label: t('common.refresh'),
        icon: <RefreshCw className="size-4" />,
        onClick: () => { void load() },
      }}
    >
      {runtime && (
        <div className="space-y-6">
          <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
            {runtime.cache.map((item) => {
              const hostInfo = runtime.host.cache.find(h => h.service === item.service)
              return (
                <Card key={item.service}>
                  <CardHeader
                    title={item.service === 'redis' ? 'Redis' : 'Memcached'}
                    subtitle={hostInfo?.version ? `v${toAsciiDigits(hostInfo.version)}` : hostInfo?.reason ?? undefined}
                    actions={<StatusBadge tone={unitTone(item.state)} label={item.state} />}
                  />
                  <CardBody className="ds-form">
                    <div className="text-[13px] text-text-2">
                      {tr(locale, 'Unix socket', 'مقبس Unix')}: <TechnicalCode>{item.socket}</TechnicalCode>
                    </div>
                    <div className="text-[13px] text-text-2">
                      {tr(locale, 'Current usage', 'الاستخدام الحالي')}: {item.memoryBytes !== null ? formatBytes(item.memoryBytes, locale, 'iec') : '—'}
                    </div>
                    <Field label={tr(locale, 'Memory limit (MiB)', 'حد الذاكرة (MiB)')}>
                      {({ id }) => (
                        <Input
                          id={id}
                          type="number"
                          min={8}
                          max={runtime.plan.cacheMaxMb}
                          value={memMb[item.service]}
                          onChange={(e) => setMemMb(prev => ({ ...prev, [item.service]: e.target.value }))}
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
                              expectedRevision: runtime.revision,
                              service: item.service,
                              enabled: !item.enabled,
                              memoryMb: Number(memMb[item.service]) || 64,
                            })
                            pushToast({ title: tr(locale, 'Cache updated', 'تم تحديث التخزين المؤقت'), tone: 'ok' })
                            await load()
                          } catch (err) {
                            pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                          } finally {
                            setBusy(false)
                          }
                        }}
                      >
                        {item.enabled ? tr(locale, 'Disable', 'تعطيل') : tr(locale, 'Enable', 'تفعيل')}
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
                            pushToast({ title: tr(locale, 'Cache flushed', 'تم تفريغ الذاكرة المؤقتة'), tone: 'ok' })
                            await load()
                          } catch (err) {
                            pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                          } finally {
                            setBusy(false)
                          }
                        }}
                      >
                        {tr(locale, 'Flush keys', 'تفريغ المفاتيح')}
                      </Button>
                    </div>
                  </CardBody>
                </Card>
              )
            })}
          </div>

          {edgeCache && (
            <Card>
              <CardHeader
                title={tr(locale, 'NGINX edge page cache', 'التخزين المؤقت للحافة NGINX')}
                subtitle={edgeCache.purgedAt ? `${tr(locale, 'Last purged', 'آخر تفريغ')}: ${toAsciiDigits(edgeCache.purgedAt.slice(0, 10))}` : undefined}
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
                      const next = await apiPost<EdgeCacheView>('/api/account/edge-cache', {
                        expectedRevision: edgeCache.revision,
                        op: edgeCache.enabled ? 'disable' : 'enable',
                      })
                      setEdgeCache(next)
                      pushToast({ title: tr(locale, 'Edge cache updated', 'تم تحديث التخزين المؤقت للحافة'), tone: 'ok' })
                    } catch (err) {
                      pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                    } finally {
                      setBusy(false)
                    }
                  }}
                >
                  {edgeCache.enabled ? tr(locale, 'Disable edge cache', 'تعطيل') : tr(locale, 'Enable edge cache', 'تفعيل')}
                </Button>
                <Button
                  variant="secondary"
                  size="sm"
                  disabled={busy}
                  onClick={async () => {
                    setBusy(true)
                    try {
                      const next = await apiPost<EdgeCacheView>('/api/account/edge-cache', {
                        expectedRevision: edgeCache.revision,
                        op: 'purge',
                      })
                      setEdgeCache(next)
                      pushToast({ title: tr(locale, 'Edge cache purged', 'تم تفريغ التخزين المؤقت للحافة'), tone: 'ok' })
                    } catch (err) {
                      pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                    } finally {
                      setBusy(false)
                    }
                  }}
                >
                  {tr(locale, 'Purge all cache', 'تفريغ الكل')}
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
  const [view, setView] = useState<HtaccessView | null>(null)
  const [content, setContent] = useState('')
  const [loading, setLoading] = useState(false)
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState<{ message: string; unknownOutcome?: boolean } | null>(null)

  useEffect(() => {
    if (!domainId && domains.length > 0) setDomainId(domains[0]!.id)
  }, [domains, domainId])

  const load = useCallback(async () => {
    if (!domainId) return
    setLoading(true)
    setError(null)
    try {
      const res = await apiGet<HtaccessView>(`/api/domains/${domainId}/htaccess`)
      setView(res)
      setContent(res.document.content)
    } catch (err) {
      setError(formatApiError(err, t('states.errorDefaultBody')))
    } finally {
      setLoading(false)
    }
  }, [domainId, t])

  useEffect(() => {
    void load()
  }, [load])

  const versionCols = useMemo<DataTableColumn<HtaccessView['versions'][number]>[]>(() => [
    {
      id: 'at',
      header: tr(locale, 'Timestamp', 'التوقيت'),
      cell: r => <FormattedTime value={r.at} locale={locale} />,
      sortValue: r => r.at,
      mobileRole: 'primary',
    },
    {
      id: 'state',
      header: t('common.status'),
      cell: r => <StatusBadge tone={r.current ? 'ok' : r.state === 'failed' ? 'bad' : 'neutral'} label={r.current ? tr(locale, 'Current', 'الحالي') : r.state} />,
      mobileRole: 'metric',
    },
    {
      id: 'size',
      header: tr(locale, 'Size', 'الحجم'),
      cell: r => formatBytes(r.sizeBytes, locale, 'iec'),
      numeric: true,
      mobileRole: 'secondary',
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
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
              setView(res)
              setContent(res.document.content)
              pushToast({ title: tr(locale, '.htaccess restored', 'تمت استعادة .htaccess'), tone: 'ok' })
            } catch (err) {
              pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
            } finally {
              setSaving(false)
            }
          }}
        >
          {tr(locale, 'Restore', 'استعادة')}
        </Button>
      ),
    },
  ], [domainId, locale, pushToast, saving, t, view])

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      capability={view && !view.capabilities.canSave ? 'host-gated' : 'verified'}
      loading={domainsLoading || (loading && !view)}
      error={domainsError ? { message: domainsError } : error}
      onRetry={() => { if (domainsError) void reloadDomains(); else void load() }}
    >
      {view && (
        <div className="space-y-6">
          <Card>
            <CardHeader
              title={<TechnicalCode>{view.context.path}</TechnicalCode>}
              subtitle={view.capabilities.reason ?? `${tr(locale, 'Engine', 'المحرك')}: ${view.context.engine}`}
              actions={
                domains.length > 0 ? (
                  <div className="min-w-[200px]">
                    <Select
                      value={domainId}
                      ariaLabel={tr(locale, 'Domain', 'النطاق')}
                      options={domains.map(d => ({ value: d.id, label: d.name }))}
                      onValueChange={setDomainId}
                    />
                  </div>
                ) : null
              }
            />
            <CardBody className="space-y-4">
              <Field label={tr(locale, '.htaccess directives (64 KiB max)', 'محتوى .htaccess (الحد الأقصى 64 KiB)')}>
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
              {view.validation && !view.validation.valid && (
                <ErrorState
                  title={tr(locale, 'Syntax or policy validation failed', 'فشل التحقق من الصياغة أو السياسة')}
                  message={view.validation.issues.map(i => `L${i.line}: ${i.code}`).join('; ')}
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
                        expectedRevision: view.document.revision,
                      })
                      setView(res)
                      pushToast({
                        title: res.validation?.valid ? tr(locale, 'Syntax valid', 'الصياغة سليمة') : tr(locale, 'Validation issues found', 'وُجدت أخطاء في الصياغة'),
                        tone: res.validation?.valid ? 'ok' : 'warn',
                      })
                    } catch (err) {
                      pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                    } finally {
                      setSaving(false)
                    }
                  }}
                >
                  {tr(locale, 'Validate', 'تحقق')}
                </Button>
                <Button
                  variant="primary"
                  loading={saving}
                  disabled={!view.capabilities.canSave}
                  onClick={async () => {
                    setSaving(true)
                    try {
                      const res = await apiPut<HtaccessView>(`/api/domains/${domainId}/htaccess`, {
                        content,
                        expectedRevision: view.document.revision,
                      })
                      setView(res)
                      setContent(res.document.content)
                      pushToast({ title: tr(locale, '.htaccess saved', 'تم حفظ .htaccess'), tone: 'ok' })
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
            getRowId={r => r.id}
            getRowLabel={r => r.at}
            searchable={false}
            emptyTitle={tr(locale, 'No saved history yet', 'لا يوجد سجل محفوظات بعد')}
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
  readonly reason: string | null
  readonly policy: {
    readonly compression: 'on' | 'off'
    readonly types: readonly string[]
    readonly minLength: number | null
    readonly proxied: readonly string[]
    readonly cache: { readonly configured: boolean; readonly maxSize: string | null }
  } | null
  readonly domains: readonly { readonly name: string; readonly redirect: boolean; readonly suspended: boolean }[]
}

export function OptimizeWebsitePage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const [data, setData] = useState<SwOptimizeView | null>(null)
  const [runtimeRev, setRuntimeRev] = useState<string | null>(null)
  const [compMode, setCompMode] = useState<'default' | 'disabled' | 'all' | 'types'>('default')
  const [compTypes, setCompTypes] = useState('text/html, text/css, application/javascript, application/json')
  const [loading, setLoading] = useState(true)
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState<{ message: string; unknownOutcome?: boolean } | null>(null)

  const load = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const [opt, rt] = await Promise.all([
        apiGet<SwOptimizeView>('/api/account/optimize'),
        apiGet<AccountRuntimeView>('/api/account/runtime').catch(() => null),
      ])
      setData(opt)
      if (rt) {
        setRuntimeRev(rt.revision)
        if (rt.compression) {
          setCompMode(rt.compression.mode)
          if (rt.compression.types.length > 0) setCompTypes(rt.compression.types.join(', '))
        }
      }
    } catch (err) {
      setError(formatApiError(err, t('states.errorDefaultBody')))
    } finally {
      setLoading(false)
    }
  }, [t])

  useEffect(() => {
    void load()
  }, [load])

  const stats = useMemo<StatItem[]>(() => [
    {
      id: 'gzip',
      label: tr(locale, 'Edge compression', 'ضغط الحافة'),
      value: data?.policy ? data.policy.compression.toUpperCase() : '—',
      badge: { tone: data?.policy?.compression === 'on' ? 'ok' : 'neutral', label: data?.state ?? '—' },
    },
    {
      id: 'min',
      label: tr(locale, 'Min length', 'الحد الأدنى للحجم'),
      value: data?.policy?.minLength !== null && data?.policy?.minLength !== undefined ? formatBytes(data.policy.minLength, locale, 'iec') : '—',
    },
    {
      id: 'types',
      label: tr(locale, 'MIME types', 'أنواع MIME'),
      value: formatNumber(data?.policy?.types.length ?? 0, locale),
    },
    {
      id: 'domains',
      label: tr(locale, 'Eligible sites', 'المواقع المؤهلة'),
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
      onRetry={() => { void load() }}
    >
      {data && (
        <div className="space-y-6">
          <StatStrip items={stats} />
          <Card>
            <CardHeader title={tr(locale, 'Compression configuration', 'إعدادات الضغط')} />
            <CardBody>
              <form
                className="ds-form max-w-lg"
                onSubmit={async (e: FormEvent) => {
                  e.preventDefault()
                  if (!runtimeRev || saving) return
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
                    pushToast({ title: tr(locale, 'Compression policy saved', 'تم حفظ سياسة الضغط'), tone: 'ok' })
                    await load()
                  } catch (err) {
                    pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                  } finally {
                    setSaving(false)
                  }
                }}
              >
                <Field label={tr(locale, 'Compression mode', 'وضع الضغط')}>
                  {({ id }) => (
                    <Select
                      id={id}
                      value={compMode}
                      onValueChange={(v) => setCompMode(v as typeof compMode)}
                      options={[
                        { value: 'default', label: tr(locale, 'Server default', 'افتراضي الخادم') },
                        { value: 'all', label: tr(locale, 'Compress all eligible content', 'ضغط جميع المحتوى المؤهل') },
                        { value: 'types', label: tr(locale, 'Specific MIME types', 'أنواع MIME محددة') },
                        { value: 'disabled', label: tr(locale, 'Disabled', 'معطل') },
                      ]}
                    />
                  )}
                </Field>
                {compMode === 'types' && (
                  <Field label={tr(locale, 'MIME types (comma-separated)', 'أنواع MIME (مفصولة بفاصلة)')}>
                    {({ id }) => (
                      <Input id={id} value={compTypes} onChange={(e) => setCompTypes(e.target.value)} technicalLtr />
                    )}
                  </Field>
                )}
                <div>
                  <Button type="submit" variant="primary" loading={saving} disabled={!runtimeRev}>
                    {t('common.save')}
                  </Button>
                </div>
              </form>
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
  const [data, setData] = useState<AccountPackagesView | null>(null)
  const [loading, setLoading] = useState(true)
  const [busy, setBusy] = useState(false)
  const [searchQuery, setSearchQuery] = useState('')
  const [error, setError] = useState<{ message: string; unknownOutcome?: boolean } | null>(null)

  const load = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      setData(await apiGet<AccountPackagesView>('/api/account/packages'))
    } catch (err) {
      setError(formatApiError(err, t('states.errorDefaultBody')))
    } finally {
      setLoading(false)
    }
  }, [t])

  useEffect(() => {
    void load()
  }, [load])

  const pkgOp = async (op: 'install' | 'update' | 'reinstall' | 'remove', name: string) => {
    if (!data || busy) return
    setBusy(true)
    try {
      const next = await apiPost<AccountPackagesView>('/api/account/packages', {
        op,
        name,
        expectedRevision: data.revision,
      })
      setData(next)
      pushToast({ title: tr(locale, 'Package updated', 'تم تحديث الحزمة'), description: name, tone: 'ok' })
    } catch (err) {
      pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
    } finally {
      setBusy(false)
    }
  }

  const stats = useMemo<StatItem[]>(() => [
    {
      id: 'php',
      label: tr(locale, 'PHP version', 'إصدار PHP'),
      value: data?.phpVersion ? <Bdi>{toAsciiDigits(data.phpVersion)}</Bdi> : '—',
    },
    {
      id: 'engine',
      label: tr(locale, 'PEAR installer', 'مثبّت PEAR'),
      value: data?.engine ? t('common.active') : t('common.unavailable'),
      badge: { tone: data?.engine ? 'ok' : 'warn', label: data?.engine ? t('common.enabled') : t('common.unavailable') },
    },
    {
      id: 'installed',
      label: tr(locale, 'Installed packages', 'الحزم المثبتة'),
      value: formatNumber(data?.packages.length ?? 0, locale),
    },
    {
      id: 'system',
      label: tr(locale, 'System packages', 'حزم النظام'),
      value: formatNumber(data?.system.length ?? 0, locale),
    },
  ], [data, locale, t])

  const installedCols = useMemo<DataTableColumn<{ readonly name: string; readonly version: string }>[]>(() => [
    {
      id: 'name',
      header: tr(locale, 'Package', 'الحزمة'),
      cell: r => <TechnicalCode>{r.name}</TechnicalCode>,
      sortValue: r => r.name,
      mobileRole: 'primary',
    },
    {
      id: 'version',
      header: tr(locale, 'Version', 'الإصدار'),
      cell: r => <StatusBadge tone="ok" label={toAsciiDigits(r.version)} />,
      mobileRole: 'metric',
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <div className="inline-flex flex-wrap justify-end gap-2">
          <Button variant="secondary" size="sm" disabled={busy} onClick={() => { void pkgOp('update', r.name) }}>
            {tr(locale, 'Update', 'تحديث')}
          </Button>
          <Button variant="danger" size="sm" disabled={busy} onClick={() => { void pkgOp('remove', r.name) }}>
            {t('common.delete')}
          </Button>
        </div>
      ),
    },
  ], [busy, data, locale, t])

  const searchCols = useMemo<DataTableColumn<AccountPackagesView['results'][number]>[]>(() => [
    {
      id: 'name',
      header: tr(locale, 'Available package', 'الحزمة المتاحة'),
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
      header: tr(locale, 'Version', 'الإصدار'),
      cell: r => <Bdi>{toAsciiDigits(r.version ?? '—')}</Bdi>,
      mobileRole: 'metric',
    },
    {
      id: 'install',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <Button variant="primary" size="sm" disabled={busy || !data?.engine} leadingIcon={<Download className="size-3.5" />} onClick={() => { void pkgOp('install', r.name) }}>
          {tr(locale, 'Install', 'تثبيت')}
        </Button>
      ),
    },
  ], [busy, data?.engine, locale, t])

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      capability={data?.engine ? 'verified' : 'host-gated'}
      loading={loading && !data}
      error={error}
      onRetry={() => { void load() }}
    >
      {data && (
        <div className="space-y-6">
          <StatStrip items={stats} />

          <Card>
            <CardHeader title={tr(locale, 'Include path & PEAR search', 'مسار التضمين والبحث عن PEAR')} />
            <CardBody className="space-y-4">
              <div className="rounded-control bg-code text-code-text p-3 font-mono text-[12px] overflow-x-auto">
                <Bdi>{data.includeSnippet}</Bdi>
              </div>
              <form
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
                    setData(next)
                  } catch (err) {
                    pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                  } finally {
                    setBusy(false)
                  }
                }}
              >
                <div className="flex-1 min-w-[220px]">
                  <Field label={tr(locale, 'Search PEAR repository', 'بحث في مستودع PEAR')}>
                    {({ id }) => (
                      <Input id={id} value={searchQuery} onChange={(e) => setSearchQuery(e.target.value)} placeholder="Mail_Mime" technicalLtr />
                    )}
                  </Field>
                </div>
                <Button type="submit" variant="primary" loading={busy} disabled={!data.engine}>
                  {t('common.search')}
                </Button>
              </form>
            </CardBody>
          </Card>

          {data.results.length > 0 && (
            <DataTable
              rows={data.results}
              columns={searchCols}
              getRowId={r => r.name}
              getRowLabel={r => r.name}
            />
          )}

          <DataTable
            rows={data.packages}
            columns={installedCols}
            getRowId={r => r.name}
            getRowLabel={r => r.name}
            emptyTitle={tr(locale, 'No user PEAR packages installed', 'لا توجد حزم PEAR مثبتة للمستخدم')}
          />
        </div>
      )}
    </OpsPageShell>
  )
}
