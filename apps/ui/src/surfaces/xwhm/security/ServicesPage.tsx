import { useCallback, useMemo, useState } from 'react'
import { Play, Power, RefreshCw, RotateCcw } from 'lucide-react'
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
import { expectedServices, hostServiceTone, type HostServiceRow } from '../../../lib/host-services.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { DaemonList } from '../server/DaemonList.tsx'
import { ServiceWatchdog } from '../server/HostWatch.tsx'
import { describeApiError, useSecurityText } from './i18n.ts'
import { HostNoticeCard, SecurityPageShell } from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import './messages.ts'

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
  const { locale, t, formatTs, formatNum } = useSecurityText()
  const { pushToast } = useToast()

  const [tab, setTab] = useState<'core' | 'units' | 'daemons' | 'watchdog'>('core')
  const [stateFilter, setStateFilter] = useState<string>('all')
  const [pendingAction, setPendingAction] = useState<PendingAction | null>(null)
  const [starting, setStarting] = useState<string | null>(null)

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

  const unitTone = (active: string | null): StatusTone => {
    if (active === 'active') return 'ok'
    if (active === 'failed') return 'bad'
    if (active === 'inactive' || active === 'deactivating') return 'warn'
    return 'neutral'
  }

  const runUnitAction = useCallback(async (action: 'restart' | 'enable' | 'disable', unit: string) => {
    if (!manager?.revision) {
      throw new Error(t('xwhmSecurity.services.serviceInventoryRevisionUnavailable'))
    }
    await apiPost('/api/server/service-manager/action', { action, unit, expectedRevision: manager.revision })
    pushToast({
      tone: 'ok',
      title: t('xwhmSecurity.services.serviceActionSubmitted'),
      description: unit,
    })
    await loadData()
  }, [loadData, manager?.revision, pushToast, t])

  const enableOnBoot = useCallback(async (unit: string) => {
    try {
      await runUnitAction('enable', unit)
    } catch (err) {
      const info = describeApiError(err, locale)
      pushToast({
        tone: info.unknownOutcome ? 'warn' : 'bad',
        title: t('xwhmSecurity.services.couldNotEnableService'),
        description: info.message,
      })
    }
  }, [locale, pushToast, runUnitAction, t])

  const startCore = useCallback(async (row: HostServiceRow) => {
    setStarting(row.id)
    try {
      await apiPost(`/api/server/services/${encodeURIComponent(row.id)}/restart`, {})
      pushToast({ tone: 'ok', title: t('xwhmSecurity.services.serviceStarted'), description: row.label })
    } catch (err) {
      const info = describeApiError(err, locale)
      pushToast({
        tone: info.unknownOutcome ? 'warn' : 'bad',
        title: t('xwhmSecurity.services.couldNotStartService'),
        description: info.message,
      })
    } finally {
      setStarting(null)
    }
    await loadData()
  }, [loadData, locale, pushToast, t])

  const executePending = async () => {
    if (!pendingAction) return
    if (pendingAction.kind === 'core-restart') {
      await apiPost(`/api/server/services/${encodeURIComponent(pendingAction.id)}/restart`, {})
      pushToast({
        tone: 'ok',
        title: t('xwhmSecurity.services.serviceRestarted'),
        description: pendingAction.label,
      })
      await loadData()
      return
    }
    if (pendingAction.kind === 'reboot') {
      if (!manager?.revision) {
        throw new Error(t('xwhmSecurity.services.serviceInventoryRevisionUnavailable'))
      }
      await apiPost('/api/server/service-manager/action', {
        action: 'reboot',
        expectedRevision: manager.revision,
      })
      pushToast({
        tone: 'warn',
        title: t('xwhmSecurity.services.serverRebootRequested'),
        description: t('xwhmSecurity.services.confirmBootTimeAfterReconnection'),
      })
      return
    }
    await runUnitAction(pendingAction.action, pendingAction.unit)
  }

  const coreColumns = useMemo<DataTableColumn<HostServiceRow>[]>(
    () => [
      {
        id: 'label',
        header: t('xwhmSecurity.services.service'),
        sortValue: (row) => row.label,
        mobileRole: 'primary',
        cell: (row) => (
          <div className="flex flex-col gap-0.5">
            <span className="font-semibold text-text">{row.label}</span>
            {row.fpm && row.fpm.masters > 0 && (
              <span className="text-[12px] leading-[18px] text-muted tabular-nums">
                {t('xwhmSecurity.services.runningMastersPoolsActive', {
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
        header: t('xwhmSecurity.services.systemdUnit'),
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
        header: t('common.status'),
        sortValue: (row) => row.state,
        mobileRole: 'metric',
        cell: (row) => <StatusBadge tone={hostServiceTone(row.state)} label={stateLabel(locale, row.state)} />,
      },
      {
        id: 'actions',
        header: t('xwhmSecurity.common.actions'),
        align: 'end',
        mobileRole: 'actions',
        cell: (row) => {
          // Nothing to run: not installed, not checked, or a PHP version no site uses.
          if (!expectedServices([row]).length) return <span className="text-muted">—</span>
          // Starting a stopped service interrupts nobody, so it runs at once.
          const stopped = row.state === 'inactive'
          return (
            <div className="flex justify-end">
              <Button
                variant="secondary"
                size="sm"
                loading={starting === row.id}
                leadingIcon={stopped ? <Play className="size-3.5" aria-hidden="true" /> : <RotateCcw className="size-3.5" aria-hidden="true" />}
                onClick={() => stopped ? void startCore(row) : setPendingAction({ kind: 'core-restart', id: row.id, label: row.label })}
              >
                {t(stopped ? 'xwhmSecurity.services.start' : 'xwhmSecurity.services.restart')}
              </Button>
            </div>
          )
        },
      },
    ],
    [t, formatNum, locale, starting, startCore],
  )

  const unitColumns = useMemo<DataTableColumn<ServiceManagerUnit>[]>(
    () => [
      {
        id: 'unit',
        header: t('xwhmSecurity.services.unit'),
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
        header: t('xwhmSecurity.services.runtimeState'),
        sortValue: (row) => row.active ?? '',
        mobileRole: 'metric',
        cell: (row) => (
          <StatusBadge
            tone={unitTone(row.active)}
            label={row.active ? `${stateLabel(locale, row.active)}${row.sub ? ` (${stateLabel(locale, row.sub)})` : ''}` : t('xwhmSecurity.services.unloaded')}
          />
        ),
      },
      {
        id: 'boot',
        header: t('xwhmSecurity.services.bootState'),
        sortValue: (row) => row.boot ?? '',
        mobileRole: 'secondary',
        cell: (row) => (
          <StatusBadge
            tone={row.boot === 'enabled' ? 'ok' : row.boot === 'disabled' ? 'neutral' : 'info'}
            label={row.boot ? stateLabel(locale, row.boot) : '—'}
          />
        ),
      },
      {
        id: 'actions',
        header: t('xwhmSecurity.common.actions'),
        align: 'end',
        mobileRole: 'actions',
        cell: (row) => {
          const canManage = Boolean(manager?.manage)
          const items = [
            ...(row.restart
              ? [
                  {
                    id: 'restart',
                    label: t('xwhmSecurity.services.restartUnit'),
                    disabled: !canManage,
                    onSelect: () => setPendingAction({ kind: 'unit', action: 'restart', unit: row.unit }),
                  },
                ]
              : []),
            ...(row.bootEditable && row.boot === 'disabled'
              ? [
                  {
                    id: 'enable',
                    label: t('xwhmSecurity.services.enableBoot'),
                    disabled: !canManage,
                    onSelect: () => void enableOnBoot(row.unit),
                  },
                ]
              : []),
            ...(row.bootEditable && row.boot === 'enabled'
              ? [
                  {
                    id: 'disable',
                    label: t('xwhmSecurity.services.disableBoot'),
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
            <span className="text-[12px] text-muted">{t('xwhmSecurity.common.protected')}</span>
          )
        },
      },
    ],
    [enableOnBoot, t, manager?.manage],
  )

  const confirmCopy = useMemo(() => {
    if (!pendingAction) return null
    if (pendingAction.kind === 'core-restart') {
      return {
        title: t('xwhmSecurity.services.restartLabel', { label: pendingAction.label }),
        description: t('xwhmSecurity.services.whoeverUsesServiceDisconnectedFew'),
        target: pendingAction.label,
        reversible: false,
        destructive: false,
        confirmLabel: t('xwhmSecurity.services.restart'),
      }
    }
    if (pendingAction.kind === 'reboot') {
      return {
        title: t('xwhmSecurity.services.rebootServer'),
        description: t('xwhmSecurity.services.everySiteMailboxConnectionStops'),
        // The server this panel runs on.
        target: window.location.hostname,
        reversible: false,
        destructive: true,
        confirmLabel: t('xwhmSecurity.services.rebootServer'),
      }
    }
    const actionName = pendingAction.action === 'restart'
      ? t('xwhmSecurity.services.restart')
      : t('xwhmSecurity.services.disableBoot')
    return {
      title: `${actionName}: ${pendingAction.unit}`,
      description: pendingAction.action === 'restart'
        ? t('xwhmSecurity.services.whoeverUsesServiceDisconnectedUntil')
        : t('xwhmSecurity.services.serviceKeepsRunningNowBut'),
      target: pendingAction.unit,
      reversible: pendingAction.action === 'disable',
      destructive: pendingAction.action === 'disable',
      confirmLabel: actionName,
    }
  }, [pendingAction, t])

  return (
    <SecurityPageShell
      {...props}
      loading={loading}
      error={error}
      onRetry={() => void loadData()}
      primaryAction={{
        label: t('common.refresh'),
        icon: <RefreshCw className="size-4" aria-hidden="true" />,
        onClick: () => void loadData(),
      }}
      secondaryActions={
        manager?.manage
          ? [
              {
                id: 'reboot',
                label: t('xwhmSecurity.services.rebootServer'),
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
            label: t('xwhmSecurity.services.coreServicesCount', {
              count: formatNum(coreServices.length),
            }),
            content: (
              <DataTable
                rows={filteredCore}
                columns={coreColumns}
                getRowId={(row) => row.id}
                getRowLabel={(row) => row.label}
                searchPlaceholder={t('xwhmSecurity.services.searchCoreServices')}
                searchMatcher={(row, q) =>
                  row.label.toLowerCase().includes(q) || (row.unit?.toLowerCase().includes(q) ?? false)
                }
                toolbarExtra={
                  <Select
                    value={stateFilter}
                    onValueChange={setStateFilter}
                    ariaLabel={t('xwhmSecurity.services.filterState')}
                    options={[
                      { value: 'all', label: t('xwhmSecurity.services.allStates') },
                      ...['active', 'inactive', 'failed', 'unused', 'not-installed', 'unchecked']
                        .map(value => ({ value, label: stateLabel(locale, value) })),
                    ]}
                  />
                }
              />
            ),
          },
          {
            value: 'units',
            label: t('xwhmSecurity.services.systemdUnitsCount', {
              count: formatNum(manager?.units.length ?? 0),
            }),
            content:
              manager && manager.state === 'read' ? (
                <div className="space-y-4">
                  <div className="flex flex-wrap items-center justify-between gap-2 text-[13px] leading-[20px] text-muted">
                    <span data-ds-ts="true">
                      {t('xwhmSecurity.services.observed')} <Bdi>{formatTs(manager.observedAt)}</Bdi>
                    </span>
                    {manager.bootTime !== null && (
                      <span>
                        {t('xwhmSecurity.services.bootTime')} <Bdi>{formatTs(manager.bootTime * 1000)}</Bdi>
                      </span>
                    )}
                  </div>
                  <DataTable
                    rows={manager.units}
                    columns={unitColumns}
                    getRowId={(row) => row.unit}
                    getRowLabel={(row) => row.unit}
                    searchPlaceholder={t('xwhmSecurity.services.searchSystemdUnits')}
                    searchMatcher={(row, q) => row.unit.toLowerCase().includes(q)}
                  />
                </div>
              ) : (
                <HostNoticeCard
                  title={t('xwhmSecurity.services.systemdUnitInventoryUnavailable')}
                  message={
                    managerUnavailable ??
                    t('xwhmSecurity.services.connectHostAgentInspectManage')
                  }
                  onRefresh={() => void loadData()}
                />
              ),
          },
          {
            value: 'daemons',
            label: t('xwhmSecurity.services.daemons'),
            content: <DaemonList />,
          },
          { value: 'watchdog', label: t('xwhmSecurity.services.watchdog'), content: <ServiceWatchdog /> },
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
