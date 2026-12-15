import { useCallback, useEffect, useMemo, useState } from 'react'
import { RefreshCw, Wrench } from 'lucide-react'
import {
  Bdi,
  Button,
  ConfirmDialog,
  DataTable,
  StatusBadge,
  Tabs,
  useToast,
  type DataTableColumn,
  type StatusTone,
} from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { describeApiError, useSecurityText } from './i18n.ts'
import { FactGrid, HostNoticeCard, SecurityPageShell } from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'

interface ConfigHealthTarget {
  readonly token: string
  readonly path: string
  readonly reason: 'missing' | 'content_mismatch' | 'metadata_mismatch'
  readonly expectedChecksum: string
  readonly observedChecksum: string | null
}

interface ConfigHealthTest {
  readonly name: string
  readonly state: 'passed' | 'failed' | 'unavailable'
  readonly exitCode: number | null
}

interface ConfigurationHealthView {
  readonly state: 'read' | 'unavailable'
  readonly observedAt: string
  readonly revision: string | null
  readonly generation: { readonly id: number; readonly checksum: string } | null
  readonly desired: { readonly revision: number; readonly checksum: string } | null
  readonly drift: 'clean' | 'drift' | 'unavailable'
  readonly manifest: 'linked' | 'missing' | 'unavailable'
  readonly pending: boolean | null
  readonly managedFiles: number | null
  readonly targets: readonly ConfigHealthTarget[]
  readonly tests: readonly ConfigHealthTest[]
  readonly canRepair: boolean
  readonly repairReason: 'ready' | 'provider_unavailable' | 'no_drift' | 'observation_unavailable' | 'pending_changes'
}

export function ConfigHealthPage(props: WorkspacePageProps) {
  const { locale, text, formatTs, formatNum } = useSecurityText()
  const { pushToast } = useToast()

  const [tab, setTab] = useState<'tests' | 'drift'>('tests')
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<unknown>(null)
  const [health, setHealth] = useState<ConfigurationHealthView | null>(null)
  const [repairTarget, setRepairTarget] = useState<ConfigHealthTarget | null>(null)

  const loadData = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const res = await apiGet<ConfigurationHealthView>('/api/server/configuration-health')
      setHealth(res)
    } catch (err) {
      setError(err)
      setHealth(null)
    } finally {
      setLoading(false)
    }
  }, [])

  useEffect(() => {
    void loadData()
  }, [loadData])

  const handleRepair = async () => {
    if (!repairTarget || !health?.generation) return
    const res = await apiPost<{ outcome: string; view: ConfigurationHealthView }>(
      '/api/server/configuration-health/repair',
      {
        target: repairTarget.token,
        expectedGenerationId: health.generation.id,
        expectedGenerationChecksum: health.generation.checksum,
      },
    )
    setHealth(res.view)
    pushToast({
      tone: 'ok',
      title: text('Configuration file repaired', 'تم إصلاح ملف الإعدادات'),
      description: repairTarget.path,
    })
  }

  const testColumns = useMemo<DataTableColumn<ConfigHealthTest>[]>(
    () => [
      {
        id: 'name',
        header: text('Configuration check', 'فحص الإعدادات'),
        sortValue: (row) => row.name,
        mobileRole: 'primary',
        cell: (row) => (
          <span className="font-mono font-semibold text-text">
            <Bdi>{row.name}</Bdi>
          </span>
        ),
      },
      {
        id: 'exitCode',
        header: text('Exit code', 'رمز الخروج'),
        numeric: true,
        sortValue: (row) => row.exitCode ?? -1,
        mobileRole: 'secondary',
        cell: (row) => (
          <span className="font-mono tabular-nums text-text-2">
            {row.exitCode === null ? '—' : formatNum(row.exitCode)}
          </span>
        ),
      },
      {
        id: 'state',
        header: text('Result', 'النتيجة'),
        sortValue: (row) => row.state,
        mobileRole: 'metric',
        cell: (row) => {
          const tone: StatusTone = row.state === 'passed' ? 'ok' : row.state === 'failed' ? 'bad' : 'warn'
          const label =
            row.state === 'passed'
              ? text('Passed', 'ناجح')
              : row.state === 'failed'
                ? text('Failed', 'فشل')
                : text('Unavailable', 'غير متاح')
          return <StatusBadge tone={tone} label={label} />
        },
      },
    ],
    [text, formatNum],
  )

  const targetColumns = useMemo<DataTableColumn<ConfigHealthTarget>[]>(
    () => [
      {
        id: 'path',
        header: text('Managed file path', 'مسار الملف المُدار'),
        sortValue: (row) => row.path,
        mobileRole: 'primary',
        cell: (row) => (
          <span className="font-mono text-[13px] text-text">
            <Bdi>{row.path}</Bdi>
          </span>
        ),
      },
      {
        id: 'reason',
        header: text('Drift reason', 'سبب الاختلاف'),
        sortValue: (row) => row.reason,
        mobileRole: 'secondary',
        cell: (row) => {
          const label =
            row.reason === 'missing'
              ? text('Missing', 'مفقود')
              : row.reason === 'content_mismatch'
                ? text('Content mismatch', 'اختلاف المحتوى')
                : text('Metadata mismatch', 'اختلاف البيانات الوصفية')
          return <StatusBadge tone="warn" label={label} />
        },
      },
      {
        id: 'checksum',
        header: text('Expected digest', 'البصمة المتوقعة'),
        mobileRole: 'metric',
        cell: (row) => (
          <span className="font-mono text-[12px] text-muted">
            <Bdi>{row.expectedChecksum.slice(0, 12)}</Bdi>
          </span>
        ),
      },
      {
        id: 'actions',
        header: text('Actions', 'الإجراءات'),
        align: 'end',
        mobileRole: 'actions',
        cell: (row) => (
          <div className="flex justify-end">
            <Button
              variant="secondary"
              size="sm"
              disabled={!health?.canRepair}
              leadingIcon={<Wrench className="size-3.5" aria-hidden="true" />}
              onClick={() => setRepairTarget(row)}
            >
              {text('Repair file', 'إصلاح الملف')}
            </Button>
          </div>
        ),
      },
    ],
    [text, health?.canRepair],
  )

  const statusPill = useMemo(() => {
    if (!health) return undefined
    if (health.state === 'unavailable') {
      return <StatusBadge tone="warn" label={text('Host-gated', 'مقيد بالمضيف')} />
    }
    if (health.drift === 'clean' && health.tests.every((t) => t.state === 'passed')) {
      return <StatusBadge tone="ok" label={text('Clean & verified', 'سليم ومتحقق منه')} />
    }
    if (health.drift === 'drift' || health.tests.some((t) => t.state === 'failed')) {
      return <StatusBadge tone="bad" label={text('Drift detected', 'تم رصد اختلاف')} />
    }
    return <StatusBadge tone="info" label={text('Checked', 'تم الفحص')} />
  }, [health, text])

  return (
    <SecurityPageShell
      {...props}
      statusPill={statusPill}
      loading={loading}
      error={error}
      onRetry={() => void loadData()}
      primaryAction={{
        label: text('Check again', 'إعادة الفحص'),
        icon: <RefreshCw className="size-4" aria-hidden="true" />,
        onClick: () => void loadData(),
      }}
    >
      {health && health.state === 'unavailable' ? (
        <HostNoticeCard
          title={text('Configuration observations unavailable', 'ملاحظات الإعدادات غير متاحة')}
          message={text(
            'The host agent could not inspect the active configuration generation or syntax test tools.',
            'تعذر على وكيل المضيف فحص جيل الإعدادات النشط أو أدوات اختبار الصياغة.',
          )}
          onRefresh={() => void loadData()}
        />
      ) : health ? (
        <Tabs
          value={tab}
          onValueChange={(next) => setTab(next as 'tests' | 'drift')}
          items={[
            {
              value: 'tests',
              label: text('Syntax tests ({count})', 'اختبارات الصياغة ({count})', {
                count: formatNum(health.tests.length),
              }),
              content: (
                <div className="space-y-6">
                  <DataTable
                    rows={health.tests}
                    columns={testColumns}
                    getRowId={(row) => row.name}
                    getRowLabel={(row) => row.name}
                    searchPlaceholder={text('Search checks...', 'ابحث في الفحوصات...')}
                    searchMatcher={(row, q) => row.name.toLowerCase().includes(q)}
                  />
                  <FactGrid
                    columns={4}
                    items={[
                      {
                        id: 'generation',
                        label: text('Active generation', 'الجيل النشط'),
                        value: health.generation ? `#${formatNum(health.generation.id)}` : '—',
                        technical: true,
                      },
                      {
                        id: 'desired',
                        label: text('Desired revision', 'المراجعة المطلوبة'),
                        value: health.desired ? `#${formatNum(health.desired.revision)}` : '—',
                        technical: true,
                      },
                      {
                        id: 'managedFiles',
                        label: text('Managed files', 'الملفات المُدارة'),
                        value: health.managedFiles !== null ? formatNum(health.managedFiles) : '—',
                      },
                      {
                        id: 'observedAt',
                        label: text('Last observed', 'آخر رصد'),
                        value: (
                          <span data-ds-ts="true">
                            <Bdi>{formatTs(health.observedAt)}</Bdi>
                          </span>
                        ),
                      },
                    ]}
                  />
                </div>
              ),
            },
            {
              value: 'drift',
              label: text('Managed file drift ({count})', 'اختلافات الملفات ({count})', {
                count: formatNum(health.targets.length),
              }),
              content: (
                <DataTable
                  rows={health.targets}
                  columns={targetColumns}
                  getRowId={(row) => row.token}
                  getRowLabel={(row) => row.path}
                  searchPlaceholder={text('Search managed paths...', 'ابحث في المسارات...')}
                  searchMatcher={(row, q) => row.path.toLowerCase().includes(q)}
                  emptyTitle={text('No configuration drift detected', 'لا يوجد اختلاف في الإعدادات')}
                  emptyDescription={text(
                    'All managed web, mail, and DNS configuration files match the active generation.',
                    'تتطابق جميع ملفات إعدادات الويب والبريد وDNS المُدارة مع الجيل النشط.',
                  )}
                />
              ),
            },
          ]}
        />
      ) : error ? (
        <HostNoticeCard
          title={text('Configuration health unavailable', 'سلامة الإعدادات غير متاحة')}
          message={describeApiError(error, locale).message}
          tone="bad"
          onRefresh={() => void loadData()}
        />
      ) : null}

      <ConfirmDialog
        open={Boolean(repairTarget)}
        onOpenChange={(open) => {
          if (!open) setRepairTarget(null)
        }}
        title={text('Repair managed configuration file', 'إصلاح ملف الإعدادات المُدار')}
        description={text(
          'Re-render this file from the active generation and verify all daemon syntax checks pass.',
          'إعادة توليد هذا الملف من الجيل النشط والتحقق من نجاح جميع اختبارات صياغة الخدمات.',
        )}
        targetLabel={repairTarget?.path}
        confirmLabel={text('Repair & verify', 'إصلاح وتحقق')}
        onConfirm={handleRepair}
      />
    </SecurityPageShell>
  )
}
