import { RefreshCw } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Skeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { Wizard } from '../../../components/Wizard.tsx'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import { DbServicePanel } from './db-service-panel.tsx'
import {
  ApiErrorBanner,
  FactGrid,
  JobReceiptBanner,
  parseApiFailure,
  ServiceStateBadge,
  Tech,
  TimestampCell,
  useWhmPageMeta,
  type ParsedApiFailure,
  type WorkspacePageProps,
} from './shared.tsx'
import { bi, biTpl } from './shared.tsx'

interface UpgradePackageRow {
  readonly name: string
  readonly current: string | null
  readonly candidate: string
  readonly origin: string
  readonly security: boolean
  readonly kernel: boolean
  readonly held: boolean
  readonly newInstall: boolean
}

interface DbUpgradePayload {
  readonly state: 'read' | 'unavailable'
  readonly reason: string | null
  readonly observedAt: string
  readonly revision: string | null
  readonly family: 'debian' | 'rhel' | null
  readonly installed: { readonly name: string; readonly version: string } | null
  readonly running: string | null
  readonly unit: { readonly unit: string; readonly active: string } | null
  readonly packages: readonly UpgradePackageRow[]
  readonly blocked: readonly string[]
  readonly backupDirectory: string
  readonly canApply: boolean
}

export function DatabaseUpgradePage(props: WorkspacePageProps) {
  const { locale, pageTitle, breadcrumbs } = useWhmPageMeta(props)
  const { pushToast } = useToast()

  const [loading, setLoading] = useState(true)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<ParsedApiFailure | null>(null)
  const [data, setData] = useState<DbUpgradePayload | null>(null)
  const [ackRestart, setAckRestart] = useState(false)
  const [ackNoDowngrade, setAckNoDowngrade] = useState(false)
  const [confirmOpen, setConfirmOpen] = useState(false)
  const [jobReceipt, setJobReceipt] = useState<{ id: string; referenceCode?: string | null } | null>(null)

  const load = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const res = await apiGet<DbUpgradePayload>('/api/server/databases/upgrade')
      setData(res)
    } catch (err) {
      setError(parseApiFailure(err, locale))
    } finally {
      setLoading(false)
    }
  }, [locale])

  useEffect(() => {
    void load()
  }, [load])

  const submitUpgrade = async () => {
    if (!data?.revision) return
    setBusy(true)
    setError(null)
    try {
      const res = await apiPost<{ job: { id: string; referenceCode?: string | null } }>(
        '/api/server/databases/upgrade/apply',
        {
          expectedRevision: data.revision,
          acknowledgedWarnings: ['service-restart', 'no-downgrade'],
        },
      )
      setJobReceipt(res.job)
      pushToast({
        title: bi(locale, 'MariaDB upgrade job submitted.', 'تم إرسال مهمة ترقية MariaDB.'),
        tone: 'ok',
      })
    } catch (err) {
      setError(parseApiFailure(err, locale))
    } finally {
      setBusy(false)
    }
  }

  const columns = useMemo<DataTableColumn<UpgradePackageRow>[]>(() => [
    {
      id: 'name',
      header: bi(locale, 'Package', 'الحزمة'),
      cell: r => <Tech>{r.name}</Tech>,
      sortValue: r => r.name,
      mobileRole: 'primary',
    },
    {
      id: 'current',
      header: bi(locale, 'Installed', 'المثبت'),
      cell: r => (r.current ? <Tech>{r.current}</Tech> : <span className="text-muted">—</span>),
      mobileRole: 'secondary',
    },
    {
      id: 'candidate',
      header: bi(locale, 'Available', 'المتاح'),
      cell: r => <Tech>{r.candidate}</Tech>,
      mobileRole: 'metric',
    },
    {
      id: 'origin',
      header: bi(locale, 'Origin', 'المصدر'),
      cell: r => r.origin || <span className="text-muted">—</span>,
    },
    {
      id: 'security',
      header: bi(locale, 'Security', 'أمني'),
      cell: r =>
        r.security ? (
          <StatusBadge tone="warn" label={bi(locale, 'Security', 'أمني')} />
        ) : (
          <span className="text-muted">{bi(locale, 'Regular', 'عادي')}</span>
        ),
    },
  ], [locale])

  const ready = Boolean(data?.canApply) && ackRestart && ackNoDowngrade && !jobReceipt

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          <LiveReadState state={data?.state === 'read' ? 'verified' : 'host-gated'} />
        }
        primaryAction={{
          label: bi(locale, 'Refresh plan', 'تحديث الخطة'),
          icon: <RefreshCw className="size-4" />,
          disabled: loading || busy,
          onClick: () => void load(),
        }}
      />

      <ApiErrorBanner error={error} onRetry={() => void load()} locale={locale} />
      {jobReceipt && (
        <JobReceiptBanner
          jobId={jobReceipt.id}
          referenceCode={jobReceipt.referenceCode}
          message={bi(locale, 'Upgrade job submitted. Completion requires version verification.', 'تم إرسال مهمة الترقية. يكتمل التحقق بعد تأكيد الإصدار الجديد.')}
          locale={locale}
        />
      )}

      {loading && !data ? (
        <Card>
          <Skeleton heightClass="h-48" />
        </Card>
      ) : (
        <Wizard
          submitLabel={bi(locale, 'Start upgrade', 'بدء الترقية')}
          submitting={busy}
          onSubmit={() => {
            if (ready) setConfirmOpen(true)
          }}
          summaryItems={[
            {
              label: bi(locale, 'Installed package', 'الحزمة المثبتة'),
              value: data?.installed ? <Tech>{`${data.installed.name} ${data.installed.version}`}</Tech> : '—',
            },
            {
              label: bi(locale, 'Running version', 'الإصدار العامل'),
              value: data?.running ? <Tech>{data.running}</Tech> : '—',
            },
            {
              label: bi(locale, 'Pending packages', 'الحزم المعلقة'),
              value: formatNumber(data?.packages.length ?? 0, locale),
            },
            {
              label: bi(locale, 'Backup path', 'مسار النسخ الاحتياطي'),
              value: <Tech>{data?.backupDirectory ?? '/var/backups/xpanel/mariadb-upgrade'}</Tech>,
            },
          ]}
          dryRunPlan={[
            bi(locale, 'Run a full logical backup before changing packages.', 'تشغيل نسخ احتياطي منطقي كامل قبل تغيير الحزم.'),
            bi(locale, 'Apply reviewed MariaDB repository package updates.', 'تطبيق تحديثات حزم مستودع MariaDB المعتمدة.'),
            bi(locale, 'Verify service restart and database responsiveness.', 'التحقق من إعادة تشغيل الخدمة واستجابة قاعدة البيانات.'),
          ]}
          steps={[
            {
              id: 'review',
              title: bi(locale, 'Review installed server', 'مراجعة الخادم المثبت'),
              content: (
                <div className="space-y-4">
                  <FactGrid
                    columns={3}
                    items={[
                      {
                        id: 'installed',
                        label: bi(locale, 'Installed package', 'الحزمة المثبتة'),
                        value: data?.installed ? `${data.installed.name} ${data.installed.version}` : '—',
                        technical: Boolean(data?.installed),
                      },
                      {
                        id: 'unit',
                        label: bi(locale, 'Service unit', 'وحدة الخدمة'),
                        value: data?.unit ? <ServiceStateBadge state={data.unit.active} locale={locale} /> : '—',
                      },
                      {
                        id: 'observedAt',
                        label: bi(locale, 'Observed at', 'وقت الرصد'),
                        value: <TimestampCell value={data?.observedAt} locale={locale} />,
                      },
                    ]}
                  />
                  {data && data.blocked.length > 0 && (
                    <div className="rounded-control border border-warn-line bg-warn-soft p-3 text-[13px] text-text">
                      {biTpl(locale, 'Blocked by held packages: {names}', 'محجوب بسبب حزم محتجزة: {names}', {
                        names: data.blocked.join(', '),
                      })}
                    </div>
                  )}
                  <DataTable
                    rows={data?.packages ?? []}
                    columns={columns}
                    getRowId={r => r.name}
                    getRowLabel={r => r.name}
                    searchable={false}
                    emptyTitle={bi(locale, 'No pending upgrades', 'لا توجد ترقيات معلقة')}
                    emptyDescription={bi(locale, 'MariaDB is up to date for the configured repositories.', 'MariaDB محدثة وفق المستودعات المهيأة.')}
                  />
                </div>
              ),
            },
            {
              id: 'backup',
              title: bi(locale, 'Backup policy', 'سياسة النسخ الاحتياطي'),
              content: (
                <div className="space-y-4">
                  <p className="m-0 text-[14px] leading-[22px] text-text-2">
                    {bi(
                      locale,
                      'A complete logical backup is captured before package upgrades begin. If backup fails, the upgrade halts automatically.',
                      'يُؤخذ نسخ احتياطي منطقي كامل قبل بدء ترقية الحزم. إذا فشل النسخ الاحتياطي، تتوقف الترقية تلقائياً.',
                    )}
                  </p>
                  <FactGrid
                    columns={2}
                    items={[
                      {
                        id: 'dir',
                        label: bi(locale, 'Backup directory', 'مجلد النسخ الاحتياطي'),
                        value: data?.backupDirectory ?? '/var/backups/xpanel/mariadb-upgrade',
                        technical: true,
                      },
                      {
                        id: 'family',
                        label: bi(locale, 'Package manager', 'مدير الحزم'),
                        value: data?.family === 'debian' ? 'apt' : data?.family === 'rhel' ? 'dnf' : '—',
                        technical: Boolean(data?.family),
                      },
                    ]}
                  />
                </div>
              ),
            },
            {
              id: 'upgrade',
              title: bi(locale, 'Confirm & upgrade', 'التأكيد والترقية'),
              validate: () => ready,
              content: (
                <div className="space-y-4">
                  <Switch
                    checked={ackRestart}
                    onCheckedChange={setAckRestart}
                    disabled={!data?.canApply || busy}
                    label={bi(locale, 'I understand MariaDB restarts during the upgrade.', 'أفهم أن خدمة MariaDB ستُعاد تشغيلها أثناء الترقية.')}
                  />
                  <Switch
                    checked={ackNoDowngrade}
                    onCheckedChange={setAckNoDowngrade}
                    disabled={!data?.canApply || busy}
                    label={bi(locale, 'I understand repository upgrades cannot be downgraded automatically.', 'أفهم أن ترقيات المستودع لا يمكن الرجوع عنها تلقائياً.')}
                  />
                </div>
              ),
            },
          ]}
        />
      )}

      <ConfirmDialog
        open={confirmOpen}
        onOpenChange={setConfirmOpen}
        title={bi(locale, 'Start MariaDB upgrade?', 'بدء ترقية MariaDB؟')}
        description={bi(
          locale,
          'All databases are backed up first and MariaDB restarts briefly during package replacement.',
          'يتم نسخ جميع قواعد البيانات احتياطياً أولاً وتُعاد تشغيل MariaDB لفترة وجيزة.',
        )}
        destructive
        confirmLabel={bi(locale, 'Start upgrade', 'بدء الترقية')}
        onConfirm={submitUpgrade}
      />
    </div>
  )
}

interface EnginesPayload {
  readonly observedAt: string
  readonly packages: 'read' | 'unavailable'
  readonly products: Record<string, {
    readonly installed: boolean | null
    readonly package: { readonly name: string; readonly version: string } | null
    readonly service: { readonly unit: string; readonly active: string; readonly enabled: string } | null | 'unavailable'
  }>
  readonly redisConfig: { readonly path: string | null; readonly state: string; readonly facts: Record<string, unknown> | null } | null
  readonly mongodbConfig: { readonly path: string | null; readonly state: string; readonly facts: Record<string, unknown> | null } | null
}

function EngineSummaryPage({
  props,
  engine,
}: {
  readonly props: WorkspacePageProps
  readonly engine: 'redis' | 'mongodb'
}) {
  const { locale, pageTitle, breadcrumbs } = useWhmPageMeta(props)
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<ParsedApiFailure | null>(null)
  const [enginesData, setEnginesData] = useState<EnginesPayload | null>(null)

  const load = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const res = await apiGet<EnginesPayload>('/api/server/databases/engines')
      setEnginesData(res)
    } catch (err) {
      setError(parseApiFailure(err, locale))
    } finally {
      setLoading(false)
    }
  }, [locale])

  useEffect(() => {
    void load()
  }, [load])

  const product = enginesData?.products[engine]
  const cfg = engine === 'redis' ? enginesData?.redisConfig : enginesData?.mongodbConfig
  const svc = product?.service && product.service !== 'unavailable' ? product.service : null

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          <LiveReadState
            state={
              enginesData?.packages === 'unavailable'
                ? 'host-gated'
                : product?.installed === false
                  ? 'unavailable'
                  : 'verified'
            }
          />
        }
        primaryAction={{
          label: bi(locale, 'Refresh', 'تحديث'),
          icon: <RefreshCw className="size-4" />,
          disabled: loading,
          onClick: () => void load(),
        }}
      />

      <ApiErrorBanner error={error} onRetry={() => void load()} locale={locale} />

      {loading && !enginesData ? (
        <Card>
          <Skeleton heightClass="h-32" />
        </Card>
      ) : (
        <Card>
          <CardHeader title={bi(locale, 'Package & configuration summary', 'ملخص الحزمة والإعدادات')} />
          <CardBody>
            <FactGrid
              columns={4}
              items={[
                {
                  id: 'pkg',
                  label: bi(locale, 'Package', 'الحزمة'),
                  value: product?.package ? `${product.package.name} (${product.package.version})` : bi(locale, 'Not installed', 'غير مثبت'),
                  technical: Boolean(product?.package),
                },
                {
                  id: 'svc',
                  label: bi(locale, 'Service', 'الخدمة'),
                  value: <ServiceStateBadge state={svc?.active ?? (product?.installed ? 'unavailable' : 'not-installed')} locale={locale} />,
                },
                {
                  id: 'cfg',
                  label: bi(locale, 'Config file', 'ملف الإعدادات'),
                  value: cfg?.path ?? '—',
                  technical: Boolean(cfg?.path),
                },
                {
                  id: 'observedAt',
                  label: bi(locale, 'Observed at', 'وقت الرصد'),
                  value: <TimestampCell value={enginesData?.observedAt} locale={locale} />,
                },
              ]}
            />
          </CardBody>
        </Card>
      )}

      <DbServicePanel engine={engine} locale={locale} onChanged={() => void load()} />
    </div>
  )
}

export function RedisPage(props: WorkspacePageProps) {
  return <EngineSummaryPage props={props} engine="redis" />
}

export function MongodbPage(props: WorkspacePageProps) {
  return <EngineSummaryPage props={props} engine="mongodb" />
}
