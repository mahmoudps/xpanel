import { Ban, CheckCircle2, DoorOpen, Download, Gauge, Globe, Lock, Plus, RefreshCw, ShieldAlert, ShieldCheck, Upload } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import {
  Bdi, Button, Column, Columns, RunningBadge, runningState, Segmented, StatusBadge, Tabs,
} from '../../../components/index.ts'
import { apiGet, apiPut } from '../../../lib/api-client.ts'
import { formatDeadline } from '../../../lib/formatters.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { FirewallImportDialog, StagedRulesCard } from './FirewallDraft.tsx'
import { confirmChange, hasPendingState, useConfirmationWindow } from './firewall-confirmation.ts'
import { useSecurityText } from './i18n.ts'
import './messages.ts'
import { NEW_LIST } from './prefix-lists.ts'
import { PrefixListForm, SavedPrefixLists } from './PrefixLists.tsx'
import { CountriesCard, EngineCard, TrustedCard } from './protection/Access.tsx'
import { AddressTest } from './protection/AddressTest.tsx'
import { useArrangement } from './protection/Arrange.tsx'
import { AttackBand, AttackDialog } from './protection/AttackMode.tsx'
import { useChange } from './protection/change.ts'
import { BlockDialog, BlockedNow, BlockedTable, useBlocked } from './protection/Blocked.tsx'
import { Doors } from './protection/Doors.tsx'
import { Explorer } from './protection/Explorer.tsx'
import type { Bans, Firewall, FirewallRule } from './protection/firewall.ts'
import { FloodLimits, useFlood } from './protection/FloodLimits.tsx'
import { GatePath } from './protection/GatePath.tsx'
import { RANGES, stoppedBy, useHistory, useTab, withFilter, type History } from './protection/history.ts'
import { KnownAddresses, useKnown } from './protection/KnownAddresses.tsx'
import { portName, useNames } from './protection/names.ts'
import { Outgoing } from './protection/Outgoing.tsx'
import { RuleDrawer, Rules } from './protection/Rules.tsx'
import { ConfirmationBand, SecurityPageShell } from './shared.tsx'
import { readFirewall, type WorkspacePageProps } from './types.ts'

const TABS = ['overview', 'rules', 'blocked', 'known', 'access', 'flood', 'outgoing'] as const
/** The gates that stop a connection, in the order it meets them. */
const GATES = ['blocked', 'known', 'flood', 'country', 'closed'] as const

/** The columns of the chart hold one number: what all gates stopped. */
const summed = (history: History): History => ({
  ...history,
  columns: history.columns.map(column => ({ ...column, values: { stopped: stoppedBy({ totals: column.values }, GATES) } })),
})

export function FirewallPage(props: WorkspacePageProps) {
  const { locale, t, formatNum } = useSecurityText()
  const names = useNames()
  const [tab, setTab] = useTab(TABS, props.page.id === 'flood-protection' ? 'flood' : 'overview')
  const [importOpen, setImportOpen] = useState(false)
  const [attackOpen, setAttackOpen] = useState(false)
  const [blocking, setBlocking] = useState(false)
  const [editing, setEditing] = useState<{ readonly rule: FirewallRule | null } | null>(null)
  // Kept here, so an unsaved list outlives a change of the tab.
  const [listDraft, setListDraft] = useState(NEW_LIST)

  const { data, loading, error, stale, reload: readRules } = useLiveResource(async (signal) => {
    const [fwRes, bansRes] = await Promise.allSettled([
      apiGet<Firewall>('/api/firewall', { signal }),
      apiGet<Bans>('/api/firewall/bans', { signal }),
    ])
    if (fwRes.status === 'rejected') throw fwRes.reason
    if (!Array.isArray(fwRes.value?.rules) || !fwRes.value.revision || !hasPendingState(fwRes.value.pending)) {
      throw new Error(t('xwhmSecurity.firewall.couldNotVerifyFirewallRules'))
    }
    return { fw: fwRes.value, bans: bansRes.status === 'fulfilled' ? bansRes.value : null }
  }, { everyMs: 30_000 })
  const flood = useFlood()
  const known = useKnown()
  const history = useHistory()
  const fw = data?.fw ?? null
  const kernel = readFirewall(fw?.observation)
  const blocked = useBlocked(fw, data?.bans ?? null)
  const { reload: readFlood } = flood
  const reload = useCallback(async () => { await Promise.all([readRules(), readFlood()]) }, [readRules, readFlood])

  const pending = fw?.pending
  const { canConfirm, notice } = useConfirmationWindow(pending, pending?.kind ?? 'rules', reload)
  const { saving, change } = useChange(reload)
  const locked = !fw || stale || saving || (pending !== null && !canConfirm)

  const confirm = () => change(async () => {
    if (!pending || !await confirmChange(pending, pending.kind)) throw new Error(t('xwhmSecurity.firewall.refreshVerifyCurrentRules'))
  }, t('xwhmSecurity.firewall.firewallChangeConfirmed'))

  const attack = flood.data?.attack ?? null
  const arrangement = useArrangement('firewall', [
    { id: 'path', name: t('xwhmSecurity.protection.cardPath') },
    { id: 'doors', name: t('xwhmSecurity.protection.whoCanComeIn') },
    { id: 'check', name: t('xwhmSecurity.protection.cardCheck') },
    { id: 'explore', name: t('xwhmSecurity.protection.stoppedConnections') },
  ])

  const { whole, shown, past, span, filters, onFilters } = history
  const chart = useMemo(() => shown && summed(shown), [shown])
  const seen = whole?.totals.seen ?? null
  const reached = whole && seen !== null ? Math.max(0, seen - stoppedBy(whole, GATES)) : null
  const gate = filters.find(filter => filter.field === 'gate' && !filter.not)?.value ?? null
  const sshPort = fw?.observation?.doors?.find(door => door.id === 'ssh')?.ports[0] ?? '22'
  const closing = known.data?.sources.filter(source => source.mode === 'block').length ?? 0
  const top = (field: string) => shown?.top[field] ?? []

  const cards = (view: Firewall) => ({
    path: (
      <GatePath key="path" label={t('xwhmSecurity.protection.cardPath')} chosen={gate}
        onChoose={next => onFilters(next
          ? withFilter(filters, { field: 'gate', value: next, not: false })
          : filters.filter(filter => filter.field !== 'gate'))}
        start={{ name: t('xwhmSecurity.protection.connections'), note: t('xwhmSecurity.protection.fromInternet'), count: seen }}
        gates={[
          {
            id: 'blocked', icon: <Ban className="size-5" />, name: names.gate('blocked'), count: whole?.totals.blocked ?? (whole ? 0 : null),
            note: blocked ? t('xwhmSecurity.protection.addressCount', { count: blocked.length }) : '—',
          },
          {
            id: 'known', icon: <ShieldAlert className="size-5" />, name: names.gate('known'), count: whole?.totals.known ?? (whole ? 0 : null),
            note: closing ? t('xwhmSecurity.protection.knownSources', { count: closing }) : t('xwhmSecurity.protection.off'), off: closing === 0,
          },
          {
            id: 'flood', icon: <Gauge className="size-5" />, name: names.gate('flood'), count: whole?.totals.flood ?? (whole ? 0 : null),
            note: kernel?.trafficLimits === false ? t('xwhmSecurity.protection.off') : t('xwhmSecurity.protection.tooFast'),
            off: kernel?.trafficLimits === false,
          },
          {
            id: 'country', icon: <Globe className="size-5" />, name: names.gate('country'), count: whole?.totals.country ?? (whole ? 0 : null),
            note: !view.countries ? t('xwhmSecurity.protection.off')
              : view.countries.mode === 'allow' ? t('xwhmSecurity.protection.onlyCount', { count: view.countries.codes.length })
              : t('xwhmSecurity.protection.closedCount', { count: view.countries.codes.length }),
            off: !view.countries,
          },
          {
            id: 'closed', icon: <Lock className="size-5" />, name: names.gate('closed'), count: whole?.totals.closed ?? (whole ? 0 : null),
            note: view.enabled ? t('xwhmSecurity.protection.noRuleOpens') : t('xwhmSecurity.protection.off'), off: !view.enabled,
          },
        ]}
        end={{
          name: t('xwhmSecurity.protection.reachedServer'), count: reached,
          note: seen && reached !== null
            ? t('xwhmSecurity.protection.ofConnections', { share: formatNum(reached / seen, { style: 'percent', maximumFractionDigits: 0 }) })
            : t('xwhmSecurity.protection.passedEveryGate'),
        }} />
    ),
    doors: <Doors key="doors" fw={view} locked={locked} change={change} onReload={() => void reload()} />,
    check: (
      <Columns key="check" peers={!blocked?.length}>
        <AddressTest fw={view} locked={locked} change={change} onRules={() => setTab('rules')} />
        <BlockedNow rows={blocked} fw={view} locked={locked} change={change} onBlock={() => setBlocking(true)} onReload={() => void reload()} />
      </Columns>
    ),
    explore: (
      <Explorer key="explore" page="firewall" title={t('xwhmSecurity.protection.stoppedConnections')} history={chart}
        before={past?.totals.seen ? stoppedBy(past, GATES) : null}
        parts={[{ id: 'stopped', label: t('xwhmSecurity.protection.stoppedConnections') }]}
        span={span} zoomed={history.zoomed} onZoom={history.onZoom} filters={filters} onFilters={onFilters}
        views={[
          { name: t('xwhmSecurity.protection.everything'), filters: [] },
          { name: t('xwhmSecurity.protection.onlySsh'), filters: [{ field: 'port', value: sshPort, not: false }] },
        ]}
        sides={[
          { field: 'port', label: t('xwhmSecurity.protection.port'), values: top('port'), name: portName, technical: true },
          { field: 'country', label: t('xwhmSecurity.protection.country'), values: top('country'), name: names.country },
          { field: 'address', label: t('xwhmSecurity.protection.address'), values: top('address'), name: value => value, technical: true },
          {
            field: 'gate', label: t('xwhmSecurity.protection.gate'), name: names.gate,
            values: GATES.map(value => ({ value, hits: shown?.totals[value] ?? 0 })).filter(one => one.hits > 0).toSorted((a, b) => b.hits - a.hits),
          },
        ]} />
    ),
  })

  const blocks = fw?.rules.some(rule => rule.enabled && rule.action !== 'allow') ?? false
  const saved = blocks || Boolean(fw?.countries) || Object.values(fw?.doors ?? {}).some(door => door.mode !== 'open')

  return (
    <SecurityPageShell
      {...props}
      statusPill={
        fw && !stale ? (
          <RunningBadge
            state={runningState(fw.enabled, kernel?.filtering)}
            running={t('xwhmSecurity.firewall.activeNftables')}
            off={t('common.disabled')}
          />
        ) : <StatusBadge tone="warn" label={t('xwhmSecurity.common.unverified')} />
      }
      loading={loading}
      error={error ?? (stale ? new Error(t('xwhmSecurity.firewall.refreshVerifyCurrentRules')) : null)}
      onRetry={() => void reload()}
      tools={tab === 'overview' && fw && (
        <>
          <Segmented label={t('xwhmSecurity.protection.timeRange')} value={String(history.hours)} onChange={next => history.setHours(Number(next))}
            options={[
              { value: String(RANGES[0]), label: t('xwhmSecurity.protection.oneDay') },
              { value: String(RANGES[1]), label: t('xwhmSecurity.protection.sevenDays') },
              { value: String(RANGES[2]), label: t('xwhmSecurity.protection.thirtyDays') },
            ]} />
          {arrangement.button}
        </>
      )}
      primaryAction={{
        label: tab === 'rules' ? t('xwhmSecurity.protection.addRule') : t('xwhmSecurity.protection.openPort'),
        icon: tab === 'rules' ? <Plus className="size-4" aria-hidden="true" /> : <DoorOpen className="size-4" aria-hidden="true" />,
        disabled: locked,
        onClick: () => setEditing({ rule: null }),
      }}
      secondaryActions={[
        {
          id: 'import',
          label: t('xwhmSecurity.firewall.importRulesetJson'),
          icon: <Upload className="size-4" aria-hidden="true" />,
          disabled: locked,
          onSelect: () => setImportOpen(true),
        },
        {
          id: 'export',
          label: t('xwhmSecurity.firewall.exportRulesetJson'),
          icon: <Download className="size-4" aria-hidden="true" />,
          onSelect: () => {
            window.open('/api/firewall/export', '_blank', 'noopener')
          },
        },
        {
          id: 'refresh',
          label: t('common.refresh'),
          icon: <RefreshCw className="size-4" aria-hidden="true" />,
          onSelect: () => { void reload(); void history.reload() },
        },
      ]}
    >
      {pending && !stale && (
        <ConfirmationBand
          title={t('xwhmSecurity.firewall.firewallConfirmationRequired')}
          action={canConfirm && (
            <Button variant="primary" leadingIcon={<CheckCircle2 className="size-4" aria-hidden="true" />} loading={saving} onClick={() => void confirm()}>
              {t('xwhmSecurity.common.confirmConnectivity')}
            </Button>
          )}
        >
          <p data-ds-ts="true">
            {t('xwhmSecurity.firewall.automaticRollbackUnlessConfirmed')} <Bdi className="whitespace-nowrap">{formatDeadline(pending.deadline, locale)}</Bdi>
          </p>
          <p>{canConfirm ? t('xwhmSecurity.firewall.checkConnectivityConfirmManuallySame') : notice}</p>
        </ConfirmationBand>
      )}
      {attack && tab !== 'flood' && <AttackBand attack={attack} change={change} />}
      {fw && !stale && !fw.enabled && saved && (
        <ConfirmationBand
          title={t('xwhmSecurity.protection.savedNotHeld')}
          action={
            <Button variant="primary" disabled={locked} leadingIcon={<ShieldCheck className="size-4" aria-hidden="true" />}
              onClick={() => void change(() => apiPut('/api/firewall/policy', { enabled: true, blockPing: fw.blockPing, expectedRevision: fw.revision }))}>
              {t('xwhmSecurity.protection.turnOn')}
            </Button>
          }
        >
          <p>{t('xwhmSecurity.protection.savedNotHeldHint')}</p>
        </ConfirmationBand>
      )}
      {fw?.enabled && !stale && !fw.everyPort && blocks && (
        <ConfirmationBand
          title={t('xwhmSecurity.protection.blocksHoldSome')}
          action={
            <Button variant="primary" disabled={locked} leadingIcon={<ShieldCheck className="size-4" aria-hidden="true" />}
              onClick={() => void change(() => apiPut('/api/firewall/policy', { enabled: fw.enabled, blockPing: fw.blockPing, expectedRevision: fw.revision }))}>
              {t('xwhmSecurity.protection.holdEverywhere')}
            </Button>
          }
        >
          <p>{t('xwhmSecurity.protection.blocksHoldSomeHint')}</p>
        </ConfirmationBand>
      )}

      {fw?.staged && !stale && <StagedRulesCard staged={fw.staged} revision={fw.revision} locked={locked} onChanged={reload} />}
      {fw && <FirewallImportDialog open={importOpen} onOpenChange={setImportOpen} revision={fw.revision} onChanged={reload} />}

      {fw && !stale && (
        <Tabs
          value={tab}
          onValueChange={next => setTab(next as typeof tab)}
          items={[
            {
              value: 'overview',
              label: t('xwhmSecurity.protection.tabOverview'),
              content: <div className="space-y-6">{arrangement.shown.map(id => cards(fw)[id as keyof ReturnType<typeof cards>])}</div>,
            },
            {
              value: 'rules',
              label: t('xwhmSecurity.protection.tabRules'),
              keep: true,
              content: <Rules fw={fw} locked={locked} change={change} onEdit={rule => setEditing({ rule })} />,
            },
            {
              value: 'blocked',
              label: t('xwhmSecurity.protection.tabBlocked'),
              content: (
                <BlockedTable rows={blocked} fw={fw} locked={locked} change={change} onBlock={() => setBlocking(true)} onReload={() => void reload()} />
              ),
            },
            { value: 'known', label: t('xwhmSecurity.protection.tabKnown'), content: <KnownAddresses known={known} /> },
            {
              value: 'access',
              label: t('xwhmSecurity.protection.tabAccess'),
              keep: true,
              content: (
                <Columns>
                  <Column>
                    <CountriesCard fw={fw} locked={locked} change={change} />
                    <TrustedCard fw={fw} locked={locked} change={change} />
                  </Column>
                  <Column>
                    <EngineCard fw={fw} locked={locked} change={change} />
                    <SavedPrefixLists lists={fw.prefixLists} rules={fw.rules} draft={listDraft} onDraft={setListDraft} />
                    <PrefixListForm lists={fw.prefixLists} rules={fw.rules} draft={listDraft} onDraft={setListDraft} revision={fw.revision}
                      locked={locked} reload={reload} />
                  </Column>
                </Columns>
              ),
            },
            {
              value: 'flood',
              label: t('xwhmSecurity.protection.tabFlood'),
              keep: true,
              content: <FloodLimits flood={flood} pending={pending !== null} change={change} onAttack={() => setAttackOpen(true)} />,
            },
            { value: 'outgoing', label: t('xwhmSecurity.protection.tabOutgoing'), content: <Outgoing /> },
          ]}
        />
      )}

      {fw && editing && (
        <RuleDrawer key={editing.rule?.id ?? 'new'} fw={fw} rule={editing.rule} locked={locked} change={change} onClose={() => setEditing(null)} />
      )}
      {fw && blocking && <BlockDialog fw={fw} change={change} onClose={() => setBlocking(false)} />}
      {fw && attackOpen && <AttackDialog visitorCheck={fw.observation?.visitorCheck} change={change} onClose={() => setAttackOpen(false)} />}
    </SecurityPageShell>
  )
}
