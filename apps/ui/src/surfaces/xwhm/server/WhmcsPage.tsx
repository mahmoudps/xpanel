import { Download, KeyRound, RefreshCw, Save, ShoppingBag } from 'lucide-react'
import { useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  ConfirmDialog,
  DataTable,
  Dialog,
  ErrorState,
  Field,
  Input,
  LiveFormNotice,
  LiveReadState,
  PageHeader,
  Select,
  Skeleton,
  StatStrip,
  StatusBadge,
  Switch,
  Tabs,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiGet, apiPost, apiPut, readIfAllowed } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import {
  bi,
  extractErrorInfo,
  formatCount,
  formatTimestamp,
  parseCommaOrLineList,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'

interface WhmcsPlan {
  readonly id: string
  readonly name: string
  readonly accounts?: number
}

interface WhmcsResponse {
  readonly state: string
  readonly settings: {
    readonly enabled: boolean
    readonly whmcsUrl: string
    readonly allowedAddresses: readonly string[]
    readonly ssoTarget: 'xpanel' | 'xwhm' | 'xmail'
    readonly autoCreate: boolean
    readonly planMap: Record<string, string>
  }
  readonly apiIdentifier: string
  readonly token: { readonly hint: string; readonly createdAt: string } | null
  readonly updatedAt: string | null
  readonly revision: string
  readonly plans: readonly WhmcsPlan[]
  readonly secret?: string
}

interface WhmcsActivityRow {
  readonly at: string
  readonly action: string
  readonly username: string
  readonly result: string
  readonly reason: string | null
  readonly ip: string | null
}

export default function WhmcsPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()

  const { data: loaded, loading, error: loadError, reload: loadAll } = useLiveResource(async (signal) => {
    const [whmcsRes, actRes] = await Promise.all([
      apiGet<WhmcsResponse>('/api/server/panel/whmcs', { signal }),
      readIfAllowed(apiGet<{ entries: readonly WhmcsActivityRow[] }>('/api/server/panel/whmcs/activity', { signal }), { entries: [] }),
    ])
    return { whmcs: whmcsRes, activity: actRes.entries }
  })
  const data = loaded?.whmcs ?? null
  const activity = loaded?.activity ?? []
  const error = loadError ? extractErrorInfo(loadError, locale) : null

  const savedSettings = useMemo(
    () =>
      data
        ? {
            enabled: data.settings.enabled,
            whmcsUrl: data.settings.whmcsUrl,
            allowedIpsText: data.settings.allowedAddresses.join('\n'),
            ssoTarget: data.settings.ssoTarget,
            autoCreate: data.settings.autoCreate,
            planMapText: JSON.stringify(data.settings.planMap, null, 2),
            revision: data.revision,
          }
        : null,
    [data],
  )
  const settingsForm = useLiveForm(savedSettings, {
    enabled: false,
    whmcsUrl: '',
    allowedIpsText: '',
    ssoTarget: 'xpanel' as 'xpanel' | 'xwhm' | 'xmail',
    autoCreate: true,
    planMapText: '{}',
    revision: '',
  })
  const { enabled, whmcsUrl, allowedIpsText, ssoTarget, autoCreate, planMapText } = settingsForm.values
  const setEnabled = (value: boolean) => settingsForm.set('enabled', value)
  const setWhmcsUrl = (value: string) => settingsForm.set('whmcsUrl', value)
  const setAllowedIpsText = (value: string) => settingsForm.set('allowedIpsText', value)
  const setSsoTarget = (value: 'xpanel' | 'xwhm' | 'xmail') => settingsForm.set('ssoTarget', value)
  const setAutoCreate = (value: boolean) => settingsForm.set('autoCreate', value)
  const setPlanMapText = (value: string) => settingsForm.set('planMapText', value)

  const [saving, setSaving] = useState(false)
  const [rotateConfirmOpen, setRotateConfirmOpen] = useState(false)
  const [revealedToken, setRevealedToken] = useState<string | null>(null)

  const handleSave = async () => {
    if (!data) return
    let parsedPlanMap: Record<string, string>
    try {
      const obj = JSON.parse(planMapText || '{}') as unknown
      if (!obj || typeof obj !== 'object' || Array.isArray(obj)) throw new Error('invalid')
      parsedPlanMap = obj as Record<string, string>
    } catch {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Plan map must be valid JSON object', 'يجب أن تكون خريطة الباقات كائن JSON صالحاً'),
      })
      return
    }

    setSaving(true)
    try {
      await apiPut<WhmcsResponse>('/api/server/panel/whmcs', {
        enabled,
        whmcsUrl: whmcsUrl.trim(),
        allowedAddresses: parseCommaOrLineList(allowedIpsText),
        ssoTarget,
        autoCreate,
        planMap: parsedPlanMap,
        expectedRevision: settingsForm.values.revision,
      })
      settingsForm.markSaved()
      await loadAll()
      pushToast({
        tone: 'ok',
        title: bi(locale, 'WHMCS provisioning settings saved', 'تم حفظ إعدادات ربط WHMCS'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Failed to save WHMCS settings', 'تعذر حفظ إعدادات WHMCS'),
        description: parsed.message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handleRotateToken = async () => {
    if (!data) return
    const res = await apiPost<WhmcsResponse>('/api/server/panel/whmcs/token', {
      expectedRevision: data.revision,
    })
    await loadAll()
    if (res.secret) {
      setRevealedToken(res.secret)
    }
    pushToast({
      tone: 'ok',
      title: bi(locale, 'Provisioning token rotated', 'تم تدوير رمز التزويد'),
    })
  }

  // The first token replaces nothing; a new one cuts WHMCS off until it is entered there.
  const requestToken = async () => {
    if (data?.token) {
      setRotateConfirmOpen(true)
      return
    }
    try {
      await handleRotateToken()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: bi(locale, 'Could not issue the token', 'تعذر إصدار الرمز'), description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
    }
  }

  const activityColumns = useMemo<DataTableColumn<WhmcsActivityRow>[]>(
    () => [
      {
        id: 'action',
        header: bi(locale, 'Action', 'الإجراء'),
        mobileRole: 'primary',
        cell: (row) => (
          <div>
            <div className="font-medium">{row.action}</div>
            <div className="font-mono text-[12px] text-text-2"><Bdi>{row.username}</Bdi></div>
          </div>
        ),
      },
      {
        id: 'result',
        header: bi(locale, 'Result', 'النتيجة'),
        mobileRole: 'metric',
        cell: (row) => (
          <StatusBadge
            tone={row.result === 'ok' || row.result === 'succeeded' ? 'ok' : 'bad'}
            label={stateLabel(locale, row.result)}
          />
        ),
      },
      {
        id: 'ip',
        header: bi(locale, 'Source IP', 'عنوان المصدر'),
        mobileRole: 'secondary',
        cell: (row) => <span className="font-mono text-[13px]"><Bdi>{row.ip ?? '—'}</Bdi></span>,
      },
      {
        id: 'at',
        header: bi(locale, 'Time', 'الوقت'),
        sortValue: (row) => row.at,
        cell: (row) => <Bdi>{formatTimestamp(row.at, locale)}</Bdi>,
      },
    ],
    [locale],
  )

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: bi(locale, 'Save WHMCS settings', 'حفظ إعدادات WHMCS'),
          icon: <Save className="size-4" />,
          onClick: () => void handleSave(),
          disabled: loading || saving || !data,
        }}
        secondaryActions={[
          {
            id: 'rotate-token',
            label: bi(locale, 'Issue / rotate API token', 'إصدار / تدوير رمز API'),
            icon: <KeyRound className="size-4" />,
            onSelect: () => void requestToken(),
            disabled: loading || !data,
          },
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => void loadAll(),
          },
        ]}
      />

      {loading ? (
        <Skeleton heightClass="h-60" />
      ) : error ? (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={loadAll}
        />
      ) : (
        <div className="space-y-6">
          <StatStrip
            items={[
              {
                id: 'status',
                label: bi(locale, 'Provisioning status', 'حالة التزويد'),
                value: enabled ? bi(locale, 'Enabled', 'مفعل') : bi(locale, 'Disabled', 'معطل'),
                badge: {
                  tone: enabled ? 'ok' : 'neutral',
                  label: enabled ? bi(locale, 'Active', 'نشط') : bi(locale, 'Off', 'متوقف'),
                },
              },
              {
                id: 'endpoint',
                label: bi(locale, 'Provisioning endpoint', 'نقطة نهاية التزويد'),
                value: <Bdi className="block wrap-anywhere font-mono text-sm">/api/integrations/whmcs</Bdi>,
              },
              {
                id: 'token-hint',
                label: bi(locale, 'Active token', 'الرمز النشط'),
                value: data?.token?.hint ? <Bdi className="font-mono text-sm">{data.token.hint}</Bdi> : bi(locale, 'Not issued', 'لم يُصدر بعد'),
                helper: data?.token?.createdAt ? formatTimestamp(data.token.createdAt, locale) : undefined,
              },
              {
                id: 'plans-count',
                label: bi(locale, 'Hosting plans available', 'الباقات المتاحة'),
                value: formatCount(data?.plans.length ?? 0, locale),
              },
            ]}
          />

          <Tabs
            defaultValue="configuration"
            items={[
              {
                value: 'configuration',
                label: bi(locale, 'Provisioning configuration', 'إعدادات التزويد'),
                content: (
                  <div className="grid grid-cols-1 lg:grid-cols-12 gap-6">
                    <Card className="lg:col-span-7">
                      <CardHeader
                        title={bi(locale, 'Billing & provisioning integration', 'التكامل مع الفوترة والتزويد')}
                        actions={<ShoppingBag className="size-4 text-text-2" />}
                      />
                      <CardBody className="ds-form">
                        <LiveFormNotice form={settingsForm} />
                        <Switch
                          checked={enabled}
                          onCheckedChange={setEnabled}
                          label={bi(locale, 'Enable WHMCS provisioning API', 'تفعيل واجهة تزويد WHMCS')}
                        />

                        <Field label={bi(locale, 'WHMCS portal URL', 'رابط بوابة WHMCS')}>
                          {({ id }) => (
                            <Input
                              id={id}
                              type="url"
                              technicalLtr
                              value={whmcsUrl}
                              onChange={(e) => setWhmcsUrl(e.target.value)}
                              placeholder="https://billing.example.com"
                            />
                          )}
                        </Field>

                        <Field label={bi(locale, 'Allowed billing server IP / CIDR addresses', 'عناوين IP المسموحة لخادم الفوترة')}>
                          {({ id }) => (
                            <textarea
                              id={id}
                              rows={3}
                              dir="ltr"
                              value={allowedIpsText}
                              onChange={(e) => setAllowedIpsText(e.target.value)}
                              className="ds-input font-mono"
                            />
                          )}
                        </Field>

                        <Field label={bi(locale, 'Single sign-on landing surface', 'واجهة الدخول الموحد')}>
                          {({ id }) => (
                            <Select
                              id={id}
                              value={ssoTarget}
                              onValueChange={(v) => setSsoTarget(v as 'xpanel' | 'xwhm' | 'xmail')}
                              options={[
                                { value: 'xpanel', label: bi(locale, 'xPanel (User Panel)', 'xPanel (لوحة المستخدم)') },
                                { value: 'xwhm', label: bi(locale, 'xWHM (Reseller / Admin)', 'xWHM (الموزع / المدير)') },
                                { value: 'xmail', label: bi(locale, 'xMail (Webmail)', 'xMail (بريد الويب)') },
                              ]}
                            />
                          )}
                        </Field>

                        <Switch
                          checked={autoCreate}
                          onCheckedChange={setAutoCreate}
                          label={bi(locale, 'Create missing hosting packages automatically', 'إنشاء باقات الاستضافة المفقودة تلقائياً')}
                        />

                        <Field label={bi(locale, 'WHMCS package to xPanel plan mapping (JSON)', 'خريطة ربط الباقات (JSON)')}>
                          {({ id }) => (
                            <textarea
                              id={id}
                              rows={5}
                              dir="ltr"
                              value={planMapText}
                              onChange={(e) => setPlanMapText(e.target.value)}
                              className="ds-input font-mono text-[12px]"
                            />
                          )}
                        </Field>
                      </CardBody>
                      <CardFooter>
                        <Button
                          variant="primary"
                          leadingIcon={<Save className="size-4" />}
                          loading={saving}
                          onClick={() => void handleSave()}
                        >
                          {bi(locale, 'Save WHMCS settings', 'حفظ إعدادات WHMCS')}
                        </Button>
                      </CardFooter>
                    </Card>

                    <Card className="lg:col-span-5">
                      <CardHeader title={bi(locale, 'Credentials & module package', 'بيانات الاعتماد ووحدة الربط')} />
                      <CardBody className="space-y-4 text-[14px]">
                        <div className="grid min-w-0 gap-2 wrap-anywhere">
                          <span className="text-text-2">{bi(locale, 'API identifier', 'معرّف API')}</span>
                          <span className="font-mono"><Bdi>{data?.apiIdentifier ?? '—'}</Bdi></span>
                        </div>
                        <div className="grid min-w-0 gap-2 wrap-anywhere">
                          <span className="text-text-2">{bi(locale, 'Provisioning path', 'مسار التزويد')}</span>
                          <span className="font-mono text-[13px]"><Bdi>/api/integrations/whmcs</Bdi></span>
                        </div>
                        <div className="grid min-w-0 gap-2 wrap-anywhere">
                          <span className="text-text-2">{bi(locale, 'Token hint', 'تلميح الرمز')}</span>
                          <span className="font-mono"><Bdi>{data?.token?.hint ?? '—'}</Bdi></span>
                        </div>
                      </CardBody>
                      <CardFooter className="flex flex-wrap items-center gap-2">
                        <Button
                          variant="secondary"
                          leadingIcon={<KeyRound className="size-4" />}
                          onClick={() => void requestToken()}
                        >
                          {bi(locale, 'Rotate token', 'تدوير الرمز')}
                        </Button>
                        <a
                          href="/api/server/panel/whmcs/module"
                          download="xpanel_whmcs_module.zip"
                          className="ds-btn ds-btn-ghost ds-btn-md"
                        >
                          <Download className="size-4 me-1.5" />
                          {bi(locale, 'Download PHP module', 'تنزيل وحدة PHP')}
                        </a>
                      </CardFooter>
                    </Card>
                  </div>
                ),
              },
              {
                value: 'activity',
                label: bi(locale, 'Provisioning activity log', 'سجل نشاط التزويد'),
                content: (
                  <DataTable
                    rows={[...activity]}
                    columns={activityColumns}
                    getRowId={(r) => `${r.at}:${r.action}:${r.username}:${r.result}`}
                    getRowLabel={(r) => `${r.action} ${r.username}`}
                    searchable
                    emptyTitle={bi(locale, 'No WHMCS provisioning calls logged', 'لا توجد طلبات تزويد مسجلة من WHMCS')}
                    emptyDescription={bi(
                      locale,
                      'Account create, suspend, terminate, and SSO events from WHMCS appear here.',
                      'تظهر هنا عمليات الإنشاء والتعليق والإنهاء والدخول الموحد من WHMCS.',
                    )}
                  />
                ),
              },
            ]}
          />
        </div>
      )}

      <ConfirmDialog
        reversible={false}
        open={rotateConfirmOpen}
        onOpenChange={setRotateConfirmOpen}
        title={bi(locale, 'Rotate WHMCS provisioning token', 'تدوير رمز تزويد WHMCS')}
        description={bi(
          locale,
          'WHMCS cannot reach this server until you enter the new token there. The old token cannot be brought back.',
          'لن يتصل WHMCS بهذا الخادم حتى تُدخل الرمز الجديد فيه. لا يمكن إعادة الرمز القديم.',
        )}
        targetLabel={data?.token?.hint ?? ''}
        confirmLabel={bi(locale, 'Generate token', 'إنشاء الرمز')}
        destructive
        onConfirm={handleRotateToken}
      />

      <Dialog
        open={revealedToken !== null}
        onOpenChange={(open) => {
          if (!open) setRevealedToken(null)
        }}
        title={bi(locale, 'WHMCS provisioning token issued', 'تم إصدار رمز تزويد WHMCS')}
        footer={
          <Button variant="primary" onClick={() => setRevealedToken(null)}>
            {t('common.close')}
          </Button>
        }
      >
        <div className="space-y-3 text-[14px]">
          <p className="text-text-2">
            {bi(
              locale,
              'Copy this token into your WHMCS xPanel server configuration now. It will not be shown again.',
              'انسخ هذا الرمز إلى إعدادات خادم xPanel في WHMCS الآن. لن يظهر مرة أخرى.',
            )}
          </p>
          <pre dir="ltr" className="ds-code text-[13px] break-all whitespace-pre-wrap">
            {revealedToken ?? ''}
          </pre>
        </div>
      </Dialog>
    </div>
  )
}
