import { useCallback, useMemo, useState } from 'react'
import { Power, RefreshCw, RotateCcw } from 'lucide-react'
import {
  ActionMenu,
  Bdi,
  Button,
  ConfirmDialog,
  DataTable,
  Select,
  StatusBadge,
  Tabs,
  useToast,
  type DataTableColumn,
  type StatusTone,
} from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { DaemonList } from '../server/DaemonList.tsx'
import { ServiceWatchdog } from '../server/HostWatch.tsx'
import { describeApiError, useSecurityText } from './i18n.ts'
import { HostNoticeCard, SecurityPageShell } from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'
import { stateLabel as sharedStateLabel } from '../../../lib/state-labels.ts'

interface HostServiceRow {
  readonly id: string
  readonly label: string
  readonly unit: string | null
  readonly state: 'active' | 'inactive' | 'failed' | 'not-installed' | 'unchecked'
  readonly fpm?: {
    readonly version: string
    readonly masters: number
    readonly running: number
    readonly failed: number
  }
}

interface HostServicesResponse {
  readonly services: readonly HostServiceRow[]
}

interface ServiceManagerUnit {
  readonly unit: string
  readonly load: string | null
  readonly active: string | null
  readonly sub: string | null
  readonly boot: string | null
  readonly restart: boolean
  readonly bootEditable: boolean
}

interface ServiceManagerResponse {
  readonly state: 'read' | 'unavailable'
  readonly observedAt: string
  readonly revision: string | null
  readonly bootTime: number | null
  readonly units: readonly ServiceManagerUnit[]
  readonly manage: boolean
}

type PendingAction =
  | { readonly kind: 'core-restart'; readonly id: string; readonly label: string }
  | { readonly kind: 'unit'; readonly action: 'restart' | 'disable'; readonly unit: string }
  | { readonly kind: 'reboot' }

export function ServicesPage(props: WorkspacePageProps) {
  const { locale, text, formatTs, formatNum } = useSecurityText()
  const { pushToast } = useToast()

  const [tab, setTab] = useState<'core' | 'units' | 'daemons' | 'watchdog'>('core')
  const [stateFilter, setStateFilter] = useState<string>('all')
  const [pendingAction, setPendingAction] = useState<PendingAction | null>(null)

  const { data, loading, error, reload: loadData } = useLiveResource(
    async (signal) => {
      const [coreRes, mgrRes] = await Promise.allSettled([
        apiGet<HostServicesResponse>('/api/server/services', { signal }),
        apiGet<ServiceManagerResponse>('/api/server/service-manager', { signal }),
      ])
      if (coreRes.status === 'rejected' && mgrRes.status === 'rejected') throw coreRes.reason
      return {
        coreServices:
          coreRes.status === 'fulfilled' && Array.isArray(coreRes.value?.services) ? coreRes.value.services : [],
        manager: mgrRes.status === 'fulfilled' ? mgrRes.value : null,
        managerError: mgrRes.status === 'rejected' ? (mgrRes.reason as unknown) : null,
      }
    },
    { topics: ['state', 'job', 'host:services'] },
  )
  const coreServices: readonly HostServiceRow[] = data?.coreServices ?? []
  const manager = data?.manager ?? null
  const managerUnavailable =
    data && data.managerError !== null ? describeApiError(data.managerError, locale).message : null

  const filteredCore = useMemo(() => {
    if (stateFilter === 'all') return coreServices
    return coreServices.filter((row) => row.state === stateFilter)
  }, [coreServices, stateFilter])

  const stateTone = (state: HostServiceRow['state']): StatusTone => {
    if (state === 'active') return 'ok'
    if (state === 'failed') return 'bad'
    if (state === 'inactive') return 'warn'
    return 'neutral'
  }

  const stateLabel = useCallback(
    (state: HostServiceRow['state']): string => {
      switch (state) {
        case 'active':
          return text('Active', 'نشط')
        case 'inactive':
          return text('Inactive', 'متوقف')
        case 'failed':
          return text('Failed', 'فشل')
        case 'not-installed':
          return text('Not installed', 'غير مثبّت')
        default:
          return text('Unavailable', 'غير متاح')
      }
    },
    [text],
  )

  const unitTone = (active: string | null): StatusTone => {
    if (active === 'active') return 'ok'
    if (active === 'failed') return 'bad'
    if (active === 'inactive' || active === 'deactivating') return 'warn'
    return 'neutral'
  }

  const runUnitAction = useCallback(async (action: 'restart' | 'enable' | 'disable', unit: string) => {
    if (!manager?.revision) {
      throw new Error(text('Service inventory revision is unavailable.', 'مراجعة قائمة الخدمات غير متوفرة.'))
    }
    await apiPost('/api/server/service-manager/action', { action, unit, expectedRevision: manager.revision })
    pushToast({
      tone: 'ok',
      title: text('Service action submitted', 'تم إرسال إجراء الخدمة'),
      description: unit,
    })
    await loadData()
  }, [loadData, manager?.revision, pushToast, text])

  const enableOnBoot = useCallback(async (unit: string) => {
    try {
      await runUnitAction('enable', unit)
    } catch (err) {
      const info = describeApiError(err, locale)
      pushToast({
        tone: info.unknownOutcome ? 'warn' : 'bad',
        title: text('Could not enable the service', 'تعذر تفعيل الخدمة'),
        description: info.message,
      })
    }
  }, [locale, pushToast, runUnitAction, text])

  const executePending = async () => {
    if (!pendingAction) return
    if (pendingAction.kind === 'core-restart') {
      await apiPost(`/api/server/services/${encodeURIComponent(pendingAction.id)}/restart`, {})
      pushToast({
        tone: 'ok',
        title: text('Service restarted', 'تمت إعادة تشغيل الخدمة'),
        description: pendingAction.label,
      })
      await loadData()
      return
    }
    if (pendingAction.kind === 'reboot') {
      if (!manager?.revision) {
        throw new Error(text('Service inventory revision is unavailable.', 'مراجعة قائمة الخدمات غير متوفرة.'))
      }
      await apiPost('/api/server/service-manager/action', {
        action: 'reboot',
        expectedRevision: manager.revision,
      })
      pushToast({
        tone: 'warn',
        title: text('Server reboot requested', 'تم طلب إعادة تشغيل الخادم'),
        description: text('Confirm boot time after reconnection.', 'تحقق من وقت الإقلاع بعد إعادة الاتصال.'),
      })
      return
    }
    await runUnitAction(pendingAction.action, pendingAction.unit)
  }

  const coreColumns = useMemo<DataTableColumn<HostServiceRow>[]>(
    () => [
      {
        id: 'label',
        header: text('Service', 'الخدمة'),
        sortValue: (row) => row.label,
        mobileRole: 'primary',
        cell: (row) => (
          <div className="flex flex-col gap-0.5">
            <span className="font-semibold text-text">{row.label}</span>
            {row.fpm && (
              <span className="text-[12px] leading-[18px] text-muted tabular-nums">
                {text('{running}/{masters} pools active', '{running}/{masters} تجمع نشط', {
                  running: formatNum(row.fpm.running),
                  masters: formatNum(row.fpm.masters),
                })}
              </span>
            )}
          </div>
        ),
      },
      {
        id: 'unit',
        header: text('Systemd unit', 'وحدة النظام'),
        sortValue: (row) => row.unit ?? '',
        mobileRole: 'secondary',
        cell: (row) =>
          row.unit ? (
            <span className="font-mono text-[13px] text-text-2">
              <Bdi>{row.unit}</Bdi>
            </span>
          ) : (
            <span className="text-muted">—</span>
          ),
      },
      {
        id: 'state',
        header: text('Status', 'الحالة'),
        sortValue: (row) => row.state,
        mobileRole: 'metric',
        cell: (row) => <StatusBadge tone={stateTone(row.state)} label={stateLabel(row.state)} />,
      },
      {
        id: 'actions',
        header: text('Actions', 'الإجراءات'),
        align: 'end',
        mobileRole: 'actions',
        cell: (row) => {
          const canRestart = row.state !== 'not-installed' && row.state !== 'unchecked'
          return (
            <div className="flex justify-end">
              <Button
                variant="secondary"
                size="sm"
                disabled={!canRestart}
                leadingIcon={<RotateCcw className="size-3.5" aria-hidden="true" />}
                onClick={() => setPendingAction({ kind: 'core-restart', id: row.id, label: row.label })}
              >
                {text('Restart', 'إعادة تشغيل')}
              </Button>
            </div>
          )
        },
      },
    ],
    [text, formatNum, stateLabel],
  )

  const unitColumns = useMemo<DataTableColumn<ServiceManagerUnit>[]>(
    () => [
      {
        id: 'unit',
        header: text('Unit', 'الوحدة'),
        sortValue: (row) => row.unit,
        mobileRole: 'primary',
        cell: (row) => (
          <span className="font-mono font-medium text-text">
            <Bdi>{row.unit}</Bdi>
          </span>
        ),
      },
      {
        id: 'active',
        header: text('Runtime state', 'حالة التشغيل'),
        sortValue: (row) => row.active ?? '',
        mobileRole: 'metric',
        cell: (row) => (
          <StatusBadge
            tone={unitTone(row.active)}
            label={row.active ? `${sharedStateLabel(locale, row.active)}${row.sub ? ` (${sharedStateLabel(locale, row.sub)})` : ''}` : text('Unloaded', 'غير محمّل')}
          />
        ),
      },
      {
        id: 'boot',
        header: text('Boot state', 'عند الإقلاع'),
        sortValue: (row) => row.boot ?? '',
        mobileRole: 'secondary',
        cell: (row) => (
          <StatusBadge
            tone={row.boot === 'enabled' ? 'ok' : row.boot === 'disabled' ? 'neutral' : 'info'}
            label={row.boot ? sharedStateLabel(locale, row.boot) : '—'}
          />
        ),
      },
      {
        id: 'actions',
        header: text('Actions', 'الإجراءات'),
        align: 'end',
        mobileRole: 'actions',
        cell: (row) => {
          const canManage = Boolean(manager?.manage)
          const items = [
            ...(row.restart
              ? [
                  {
                    id: 'restart',
                    label: text('Restart unit', 'إعادة تشغيل الوحدة'),
                    disabled: !canManage,
                    onSelect: () => setPendingAction({ kind: 'unit', action: 'restart', unit: row.unit }),
                  },
                ]
              : []),
            ...(row.bootEditable && row.boot === 'disabled'
              ? [
                  {
                    id: 'enable',
                    label: text('Enable on boot', 'تفعيل عند الإقلاع'),
                    disabled: !canManage,
                    onSelect: () => void enableOnBoot(row.unit),
                  },
                ]
              : []),
            ...(row.bootEditable && row.boot === 'enabled'
              ? [
                  {
                    id: 'disable',
                    label: text('Disable on boot', 'تعطيل عند الإقلاع'),
                    disabled: !canManage,
                    destructive: true,
                    onSelect: () => setPendingAction({ kind: 'unit', action: 'disable', unit: row.unit }),
                  },
                ]
              : []),
          ]
          return items.length > 0 ? (
            <div className="flex justify-end">
              <ActionMenu items={items} />
            </div>
          ) : (
            <span className="text-[12px] text-muted">{text('Protected', 'محمي')}</span>
          )
        },
      },
    ],
    [enableOnBoot, text, manager?.manage],
  )

  const confirmCopy = useMemo(() => {
    if (!pendingAction) return null
    if (pendingAction.kind === 'core-restart') {
      return {
        title: text('Restart {label}', 'إعادة تشغيل {label}', { label: pendingAction.label }),
        description: text(
          'Whoever uses the service is disconnected for a few seconds. Its settings are tested first, and a service with wrong settings is not restarted.',
          'ينقطع من يستخدم الخدمة ثواني قليلة. تُفحص إعداداتها أولًا، ولا يُعاد تشغيل خدمة إعداداتها خاطئة.',
        ),
        target: pendingAction.label,
        reversible: false,
        destructive: false,
        confirmLabel: text('Restart', 'إعادة تشغيل'),
      }
    }
    if (pendingAction.kind === 'reboot') {
      return {
        title: text('Reboot server', 'إعادة تشغيل الخادم'),
        description: text(
          'Every site, mailbox and connection stops until the server is back. A reboot that has started cannot be stopped.',
          'تتوقف كل المواقع والبريد والاتصالات حتى يعود الخادم. لا يمكن إيقاف إعادة التشغيل بعد بدئها.',
        ),
        // The server this panel runs on.
        target: window.location.hostname,
        reversible: false,
        destructive: true,
        confirmLabel: text('Reboot server', 'إعادة تشغيل الخادم'),
      }
    }
    const actionName = pendingAction.action === 'restart'
      ? text('Restart', 'إعادة تشغيل')
      : text('Disable on boot', 'تعطيل عند الإقلاع')
    return {
      title: `${actionName}: ${pendingAction.unit}`,
      description: pendingAction.action === 'restart'
        ? text('Whoever uses the service is disconnected until it starts again.', 'ينقطع من يستخدم الخدمة حتى تعمل من جديد.')
        : text(
            'The service keeps running now but does not start after the next reboot. You can enable it again.',
            'تستمر الخدمة في العمل الآن لكنها لا تبدأ بعد إعادة التشغيل القادمة. يمكنك تفعيلها من جديد.',
          ),
      target: pendingAction.unit,
      reversible: pendingAction.action === 'disable',
      destructive: pendingAction.action === 'disable',
      confirmLabel: actionName,
    }
  }, [pendingAction, text])

  return (
    <SecurityPageShell
      {...props}
      loading={loading}
      error={error}
      onRetry={() => void loadData()}
      primaryAction={{
        label: text('Refresh', 'تحديث'),
        icon: <RefreshCw className="size-4" aria-hidden="true" />,
        onClick: () => void loadData(),
      }}
      secondaryActions={
        manager?.manage
          ? [
              {
                id: 'reboot',
                label: text('Reboot server', 'إعادة تشغيل الخادم'),
                icon: <Power className="size-4" aria-hidden="true" />,
                destructive: true,
                onSelect: () => setPendingAction({ kind: 'reboot' }),
              },
            ]
          : []
      }
    >
      <Tabs
        value={tab}
        onValueChange={(next) => setTab(next as typeof tab)}
        items={[
          {
            value: 'core',
            label: text('Core services ({count})', 'الخدمات الأساسية ({count})', {
              count: formatNum(coreServices.length),
            }),
            content: (
              <DataTable
                rows={filteredCore}
                columns={coreColumns}
                getRowId={(row) => row.id}
                getRowLabel={(row) => row.label}
                searchPlaceholder={text('Search core services...', 'ابحث في الخدمات الأساسية...')}
                searchMatcher={(row, q) =>
                  row.label.toLowerCase().includes(q) || (row.unit?.toLowerCase().includes(q) ?? false)
                }
                toolbarExtra={
                  <Select
                    value={stateFilter}
                    onValueChange={setStateFilter}
                    ariaLabel={text('Filter by state', 'تصفية حسب الحالة')}
                    options={[
                      { value: 'all', label: text('All states', 'جميع الحالات') },
                      { value: 'active', label: text('Active', 'نشط') },
                      { value: 'inactive', label: text('Inactive', 'متوقف') },
                      { value: 'failed', label: text('Failed', 'فشل') },
                      { value: 'not-installed', label: text('Not installed', 'غير مثبّت') },
                    ]}
                  />
                }
              />
            ),
          },
          {
            value: 'units',
            label: text('Systemd units ({count})', 'وحدات النظام ({count})', {
              count: formatNum(manager?.units.length ?? 0),
            }),
            content:
              manager && manager.state === 'read' ? (
                <div className="space-y-4">
                  <div className="flex flex-wrap items-center justify-between gap-2 text-[13px] leading-[20px] text-muted">
                    <span data-ds-ts="true">
                      {text('Observed:', 'آخر رصد:')} <Bdi>{formatTs(manager.observedAt)}</Bdi>
                    </span>
                    {manager.bootTime !== null && (
                      <span>
                        {text('Boot time:', 'وقت الإقلاع:')} <Bdi>{formatTs(manager.bootTime * 1000)}</Bdi>
                      </span>
                    )}
                  </div>
                  <DataTable
                    rows={manager.units}
                    columns={unitColumns}
                    getRowId={(row) => row.unit}
                    getRowLabel={(row) => row.unit}
                    searchPlaceholder={text('Search systemd units...', 'ابحث في وحدات النظام...')}
                    searchMatcher={(row, q) => row.unit.toLowerCase().includes(q)}
                  />
                </div>
              ) : (
                <HostNoticeCard
                  title={text('Systemd unit inventory unavailable', 'جرد وحدات النظام غير متاح')}
                  message={
                    managerUnavailable ??
                    text(
                      'Connect the host agent to inspect and manage all systemd units.',
                      'قم بتوصيل وكيل المضيف لفحص وإدارة جميع وحدات النظام.',
                    )
                  }
                  onRefresh={() => void loadData()}
                />
              ),
          },
          {
            value: 'daemons',
            label: text('Your daemons', 'خدماتك الخاصة'),
            content: <DaemonList />,
          },
          { value: 'watchdog', label: text('Watchdog', 'المراقبة'), content: <ServiceWatchdog /> },
        ]}
      />

      {confirmCopy && (
        <ConfirmDialog
          open={Boolean(pendingAction)}
          onOpenChange={(open) => {
            if (!open) setPendingAction(null)
          }}
          title={confirmCopy.title}
          description={confirmCopy.description}
          targetLabel={confirmCopy.target}
          reversible={confirmCopy.reversible}
          destructive={confirmCopy.destructive}
          confirmLabel={confirmCopy.confirmLabel}
          onConfirm={executePending}
        />
      )}
    </SecurityPageShell>
  )
}
