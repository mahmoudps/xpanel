import { useMemo, useState } from 'react'
import { ArrowDown, ArrowUp, CheckCircle2, Download, Plus, RefreshCw, ShieldOff, Trash2, Upload } from 'lucide-react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  ConfirmDialog,
  DataTable,
  Drawer,
  Field,
  Input,
  LiveFormNotice,
  Select,
  RunningBadge,
  runningState,
  StatusBadge,
  Switch,
  Tabs,
  useToast,
  type DataTableColumn,
  type StatusTone,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { isNetwork, isPortRange } from '../../../lib/form-rules.ts'
import { formatDeadline } from '../../../lib/formatters.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { runOnAll } from './bulk.ts'
import { confirmChange, hasPendingState, useConfirmationWindow, type PendingChange } from './firewall-confirmation.ts'
import { describeApiError, useSecurityText } from './i18n.ts'
import { FirewallImportDialog, StagedRulesCard, type StagedRules } from './FirewallDraft.tsx'
import { HostNoticeCard, joinLineList, ListTextareaField, parseLineList, SecurityPageShell } from './shared.tsx'
import { readFirewall, type FirewallObservation, type WorkspacePageProps } from './types.ts'
import './messages.ts'

/** The most addresses one request may unban. */
const UNBAN_LIMIT = 64

interface FirewallRule {
  readonly id: string
  readonly kind: 'port' | 'ip' | 'forward' | 'icmp' | 'prefix-list'
  readonly action: 'allow' | 'deny' | 'reject'
  readonly protocol: 'tcp' | 'udp' | 'both' | null
  readonly port: string | null
  readonly source: string | null
  readonly forwardTo: string | null
  readonly list: string | null
  readonly comment: string
  readonly enabled: boolean
}

interface PrefixList {
  readonly name: string
  readonly entries: readonly string[]
}

interface FirewallStateResponse {
  readonly rules: readonly FirewallRule[]
  readonly prefixLists: readonly PrefixList[]
  readonly revision: string
  readonly enabled: boolean
  readonly observation: FirewallObservation | null
  readonly blockPing: boolean
  readonly session: { readonly ip: string | null }
  readonly pending: PendingChange | null
  readonly confirmWindowSeconds: number
  readonly staged: StagedRules | null
}

/** The answer to a change: what is saved. The page reads the host's own state again after it. */
type FirewallChangeResponse = Omit<FirewallStateResponse, 'observation'>

interface FirewallBanEntry {
  readonly address: string
  readonly timeoutSec?: number
}

interface FirewallBansResponse {
  readonly state: 'read' | 'unavailable' | 'not_installed'
  readonly bans?: readonly FirewallBanEntry[]
}

export function FirewallPage(props: WorkspacePageProps) {
  const { locale, t, formatNum, formatDur } = useSecurityText()
  const { pushToast } = useToast()

  const [tab, setTab] = useState<'rules' | 'bans' | 'policy'>('rules')
  const [saving, setSaving] = useState(false)

  const { data, loading, error, stale, reload: loadData } = useLiveResource(async (signal) => {
    const [fwRes, bansRes] = await Promise.allSettled([
      apiGet<FirewallStateResponse>('/api/firewall', { signal }),
      apiGet<FirewallBansResponse>('/api/firewall/bans', { signal }),
    ])
    if (fwRes.status === 'rejected') throw fwRes.reason
    if (!Array.isArray(fwRes.value?.rules) || !fwRes.value.revision || !hasPendingState(fwRes.value.pending)) {
      throw new Error(t('xwhmSecurity.firewall.couldNotVerifyFirewallRules'))
    }
    return { fw: fwRes.value, bans: bansRes.status === 'fulfilled' ? bansRes.value : null }
  })
  const fw = data?.fw ?? null
  const kernel = readFirewall(fw?.observation)
  const bans = data?.bans ?? null
  const pending = fw?.pending
  const { canConfirm, notice } = useConfirmationWindow(pending, 'rules', loadData)
  const rulesLocked = !fw || stale || saving || (pending !== null && !canConfirm)

  // Policy state
  const savedPolicy = useMemo(
    () => (fw ? { enabled: fw.enabled, blockPing: fw.blockPing, revision: fw.revision } : null),
    [fw],
  )
  const policyForm = useLiveForm(savedPolicy, { enabled: false, blockPing: false, revision: '' })
  const { enabled, blockPing } = policyForm.values
  const setEnabled = (value: boolean) => policyForm.set('enabled', value)
  const setBlockPing = (value: boolean) => policyForm.set('blockPing', value)

  // Add rule drawer: the revision it was opened on, so a concurrent change is refused (409)
  const [addOpen, setAddOpenState] = useState(false)
  const [importOpen, setImportOpen] = useState(false)
  const [addRevision, setAddRevision] = useState('')
  const setAddOpen = (open: boolean) => {
    if (open) setAddRevision(fw?.revision ?? '')
    setAddOpenState(open)
  }
  const [ruleKind, setRuleKind] = useState<'port' | 'ip'>('port')
  const [ruleAction, setRuleAction] = useState<'allow' | 'deny'>('allow')
  const [ruleProtocol, setRuleProtocol] = useState<'tcp' | 'udp' | 'both'>('tcp')
  const [rulePort, setRulePort] = useState('')
  const [ruleSource, setRuleSource] = useState('')
  const [ruleComment, setRuleComment] = useState('')

  // Prefix list form: the revision the first edit was based on, so a concurrent change is refused (409)
  const [listName, setListNameState] = useState('allowlist')
  const [listEntriesText, setListEntriesTextState] = useState('')
  const [listAction, setListActionState] = useState<'allow' | 'deny'>('allow')
  const [listRevision, setListRevision] = useState<string | null>(null)
  const noteListEdit = () => setListRevision((current) => current ?? fw?.revision ?? null)
  const setListName = (value: string) => {
    noteListEdit()
    setListNameState(value)
  }
  const setListEntriesText = (value: string) => {
    noteListEdit()
    setListEntriesTextState(value)
  }
  const setListAction = (value: 'allow' | 'deny') => {
    noteListEdit()
    setListActionState(value)
  }

  // Delete confirm
  const [deleteTarget, setDeleteTarget] = useState<FirewallRule | null>(null)

  const handleConfirmPending = async () => {
    if (!pending || !canConfirm || stale || saving) return
    setSaving(true)
    try {
      if (!await confirmChange(pending, 'rules')) {
        throw new Error(t('xwhmSecurity.firewall.refreshVerifyCurrentRules'))
      }
      pushToast({
        tone: 'ok',
        title: t('xwhmSecurity.firewall.firewallChangeConfirmed'),
      })
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.firewall.confirmationCouldNotVerified'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      await loadData()
      setSaving(false)
    }
  }

  const handleSavePolicy = async () => {
    if (rulesLocked) return
    setSaving(true)
    try {
      const res = await apiPut<FirewallChangeResponse>('/api/firewall/policy', {
        enabled,
        blockPing,
        expectedRevision: policyForm.values.revision,
      })
      policyForm.markSaved()
      await loadData()
      pushToast({
        tone: 'warn',
        title: t('xwhmSecurity.firewall.firewallPolicyAppliedConfirmWithin', {
          dur: formatDur(res.confirmWindowSeconds),
        }),
      })
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.firewall.policyUpdateRefused'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handleAddRule = async () => {
    if (rulesLocked) return
    setSaving(true)
    try {
      await apiPost<FirewallChangeResponse>('/api/firewall/rules', {
        kind: ruleKind,
        action: ruleAction,
        protocol: ruleKind === 'port' ? ruleProtocol : null,
        port: rulePort.trim() || null,
        source: ruleSource.trim() || null,
        forwardTo: null,
        list: null,
        comment: ruleComment.trim(),
        enabled: true,
        expectedRevision: addRevision,
      })
      await loadData()
      setAddOpen(false)
      setRulePort('')
      setRuleSource('')
      setRuleComment('')
      pushToast({
        tone: 'warn',
        title: t('xwhmSecurity.firewall.ruleAddedConfirmKeepActive'),
      })
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.common.ruleRefused'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handleDeleteRule = async () => {
    if (rulesLocked || !deleteTarget) return
    await apiDelete<FirewallChangeResponse>(`/api/firewall/rules/${encodeURIComponent(deleteTarget.id)}`, {
      expectedRevision: fw.revision,
    })
    await loadData()
    pushToast({
      tone: 'warn',
      title: t('xwhmSecurity.firewall.ruleRemovedConfirmChange'),
    })
  }

  const handleMoveRule = async (row: FirewallRule, position: number) => {
    if (rulesLocked) return
    setSaving(true)
    try {
      await apiPost<FirewallChangeResponse>(`/api/firewall/rules/${encodeURIComponent(row.id)}/move`, {
        position,
        expectedRevision: fw.revision,
      })
      await loadData()
      pushToast({ tone: 'warn', title: t('xwhmSecurity.firewall.ruleMovedConfirmChange') })
    } catch (err) {
      pushToast({ tone: 'bad', title: t('xwhmSecurity.firewall.moveRefused'), description: describeApiError(err, locale).message })
    } finally {
      setSaving(false)
    }
  }

  const handleUnban = async (addresses: readonly string[]) => {
    if (!addresses.length) return
    setSaving(true)
    try {
      const outcome = await runOnAll(
        addresses, UNBAN_LIMIT, batch => apiPost('/api/firewall/bans/unban', { addresses: batch }), address => address,
        () => ({ tone: 'ok', title: t('xwhmSecurity.firewall.unbanSubmitted'), description: addresses.join(', ') }),
        t('xwhmSecurity.firewall.unbanFailed'), locale,
      )
      await loadData()
      pushToast(outcome)
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.firewall.unbanFailed'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handleSavePrefixList = async () => {
    if (rulesLocked) return
    setSaving(true)
    try {
      await apiPut<FirewallChangeResponse>(
        `/api/firewall/prefix-lists/${encodeURIComponent(listName.trim())}`,
        {
          entries: parseLineList(listEntriesText),
          action: listAction,
          expectedRevision: listRevision ?? fw.revision,
        },
      )
      setListRevision(null)
      await loadData()
      pushToast({
        tone: 'ok',
        title: t('xwhmSecurity.firewall.prefixListUpdated'),
      })
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.firewall.prefixListFailed'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const ruleColumns = useMemo<DataTableColumn<FirewallRule>[]>(
    () => [
      {
        id: 'match',
        header: t('xwhmSecurity.firewall.rulePort'),
        sortValue: (row) => `${row.kind}-${row.port ?? ''}`,
        mobileRole: 'primary',
        cell: (row) => {
          const isSystem = row.id.startsWith('default-')
          const label =
            row.kind === 'port'
              ? `${(row.protocol ?? 'tcp').toUpperCase()} ${row.port ?? '*'}`
              : row.kind === 'ip'
                ? row.port
                  ? `IP (${row.port})`
                  : t('xwhmSecurity.firewall.allPorts')
                : row.kind === 'prefix-list'
                  ? `@${row.list ?? ''}`
                  : row.kind.toUpperCase()
          return (
            <div className="flex flex-col gap-0.5">
              <div className="flex items-center gap-2">
                <span className="font-mono font-semibold text-text">
                  <Bdi>{label}</Bdi>
                </span>
                {isSystem && <StatusBadge tone="info" label={t('xwhmSecurity.firewall.system')} />}
              </div>
              {row.comment && <span className="text-[12px] text-muted">{row.comment}</span>}
            </div>
          )
        },
      },
      {
        id: 'source',
        header: t('xwhmSecurity.firewall.source'),
        sortValue: (row) => row.source ?? '*',
        mobileRole: 'secondary',
        cell: (row) => (
          <span className="font-mono text-[13px] text-text-2">
            <Bdi>{row.source ?? t('xwhmSecurity.firewall.any')}</Bdi>
          </span>
        ),
      },
      {
        id: 'action',
        header: t('xwhmSecurity.firewall.action'),
        sortValue: (row) => row.action,
        mobileRole: 'metric',
        cell: (row) => {
          const tone: StatusTone = row.action === 'allow' ? 'ok' : 'bad'
          const label = {
            allow: t('security.firewallAction.allow'),
            deny: t('security.firewallAction.deny'),
            reject: t('security.firewallAction.reject'),
          }[row.action]
          return <StatusBadge tone={tone} label={label} />
        },
      },
      {
        id: 'actions',
        header: t('xwhmSecurity.firewall.controls'),
        align: 'end',
        mobileRole: 'actions',
        cell: (row) => {
          const isSystem = row.id.startsWith('default-')
          const position = fw?.rules.findIndex((rule) => rule.id === row.id) ?? -1
          return (
            <div className="flex justify-end">
              <Button
                variant="ghost"
                size="sm"
                disabled={rulesLocked || position <= 0}
                aria-label={t('xwhmSecurity.firewall.moveRuleUp')}
                onClick={() => void handleMoveRule(row, position - 1)}
              >
                <ArrowUp className="size-4" aria-hidden="true" />
              </Button>
              <Button
                variant="ghost"
                size="sm"
                disabled={rulesLocked || position >= fw.rules.length - 1}
                aria-label={t('xwhmSecurity.firewall.moveRuleDown')}
                onClick={() => void handleMoveRule(row, position + 1)}
              >
                <ArrowDown className="size-4" aria-hidden="true" />
              </Button>
              <Button
                variant="ghost"
                size="sm"
                disabled={isSystem || rulesLocked}
                aria-label={t('xwhmSecurity.firewall.deleteRule')}
                onClick={() => setDeleteTarget(row)}
              >
                <Trash2 className={`size-4 ${isSystem ? 'text-muted' : 'text-bad'}`} aria-hidden="true" />
              </Button>
            </div>
          )
        },
      },
    ],
    [t, rulesLocked, fw],
  )

  const banColumns = useMemo<DataTableColumn<FirewallBanEntry>[]>(
    () => [
      {
        id: 'address',
        header: t('xwhmSecurity.common.blockedIpAddress'),
        sortValue: (row) => row.address,
        mobileRole: 'primary',
        cell: (row) => (
          <span className="font-mono font-semibold text-text">
            <Bdi>{row.address}</Bdi>
          </span>
        ),
      },
      {
        id: 'timeout',
        header: t('xwhmSecurity.firewall.remainingDuration'),
        sortValue: (row) => row.timeoutSec ?? 0,
        mobileRole: 'metric',
        cell: (row) =>
          row.timeoutSec !== undefined ? (
            <span className="tabular-nums text-text-2">{formatDur(row.timeoutSec)}</span>
          ) : (
            <span className="text-muted">{t('xwhmSecurity.firewall.permanent')}</span>
          ),
      },
      {
        id: 'actions',
        header: t('xwhmSecurity.common.actions'),
        align: 'end',
        mobileRole: 'actions',
        cell: (row) => (
          <div className="flex justify-end">
            <Button
              variant="secondary"
              size="sm"
              disabled={saving}
              leadingIcon={<ShieldOff className="size-3.5" aria-hidden="true" />}
              onClick={() => void handleUnban([row.address])}
            >
              {t('xwhmSecurity.common.unban')}
            </Button>
          </div>
        ),
      },
    ],
    [t, formatDur, saving],
  )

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
      onRetry={() => void loadData()}
      primaryAction={{
        label: t('xwhmSecurity.common.addRule'),
        icon: <Plus className="size-4" aria-hidden="true" />,
        disabled: rulesLocked,
        onClick: () => setAddOpen(true),
      }}
      secondaryActions={[
        {
          id: 'import',
          label: t('xwhmSecurity.firewall.importRulesetJson'),
          icon: <Upload className="size-4" aria-hidden="true" />,
          disabled: rulesLocked,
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
          onSelect: () => void loadData(),
        },
      ]}
    >
      {pending && !stale && (
        <div className="rounded-card border border-warn-line bg-warn-soft p-4 flex flex-wrap items-center gap-4">
          <div className="min-w-0 grow basis-64 flex flex-col gap-2" role="status">
            <span className="text-[14px] font-semibold text-text">
              {t('xwhmSecurity.firewall.firewallConfirmationRequired')}
            </span>
            <span className="text-[13px] text-text-2" data-ds-ts="true">
              {t('xwhmSecurity.firewall.automaticRollbackUnlessConfirmed')}{' '}
              <Bdi>{formatDeadline(pending.deadline)}</Bdi>
            </span>
            {pending.kind === 'rules' && (
              <span className="text-sm">
                {canConfirm
                  ? t('xwhmSecurity.firewall.checkConnectivityConfirmManuallySame')
                  : notice}
              </span>
            )}
          </div>
          {pending.kind === 'flood' ? (
            <a className="ds-btn ds-btn--primary" href="/whm/security/flood">
              {t('xwhmSecurity.firewall.reviewFloodLimits')}
            </a>
          ) : canConfirm && (
            <Button
              variant="primary"
              size="sm"
              leadingIcon={<CheckCircle2 className="size-4" aria-hidden="true" />}
              loading={saving}
              onClick={() => void handleConfirmPending()}
            >
              {t('xwhmSecurity.common.confirmConnectivity')}
            </Button>
          )}
        </div>
      )}

      {fw?.staged && !stale && (
        <StagedRulesCard staged={fw.staged} revision={fw.revision} locked={rulesLocked} onChanged={loadData} />
      )}
      {fw && <FirewallImportDialog open={importOpen} onOpenChange={setImportOpen} revision={fw.revision} onChanged={loadData} />}

      {fw && !stale && <Tabs
        value={tab}
        onValueChange={(next) => setTab(next as 'rules' | 'bans' | 'policy')}
        items={[
          {
            value: 'rules',
            label: t('xwhmSecurity.firewall.firewallRulesCount', {
              count: formatNum(fw.rules.length),
            }),
            content: (
              <DataTable
                rows={fw.rules}
                toolbarExtra={
                  <a className="ds-btn ds-btn--secondary ds-btn--sm" href="/whm/security/flood">
                    {t('xwhmSecurity.firewall.floodProtection')}
                  </a>
                }
                columns={ruleColumns}
                getRowId={(row) => row.id}
                getRowLabel={(row) => `${row.kind} ${row.port ?? row.source ?? row.id}`}
                searchPlaceholder={t('xwhmSecurity.firewall.searchPortsCidrsComments')}
                searchMatcher={(row, q) =>
                  (row.port?.toLowerCase().includes(q) ?? false) ||
                  (row.source?.toLowerCase().includes(q) ?? false) ||
                  row.comment.toLowerCase().includes(q) ||
                  row.action.toLowerCase().includes(q)
                }
              />
            ),
          },
          {
            value: 'bans',
            label: bans?.state === 'read' && Array.isArray(bans.bans)
              ? t('xwhmSecurity.firewall.temporaryBansCount', { count: formatNum(bans.bans.length) })
              : t('xwhmSecurity.firewall.temporaryBansUnavailable'),
            content:
              bans?.state === 'read' && Array.isArray(bans.bans) ? (
                <DataTable
                  rows={bans.bans}
                  columns={banColumns}
                  getRowId={(row) => row.address}
                  getRowLabel={(row) => row.address}
                  selectable
                  bulkActions={[
                    {
                      id: 'unban-selected',
                      label: t('xwhmSecurity.firewall.unbanSelected'),
                      onAction: (rows) => void handleUnban(rows.map((r) => r.address)),
                    },
                  ]}
                  searchPlaceholder={t('xwhmSecurity.firewall.searchBannedIps')}
                  searchMatcher={(row, q) => row.address.toLowerCase().includes(q)}
                  emptyTitle={t('xwhmSecurity.firewall.noActiveFirewallBans')}
                  emptyDescription={t('xwhmSecurity.firewall.temporaryKernelNftablesBlocksAppear')}
                />
              ) : (
                <HostNoticeCard
                  title={t('xwhmSecurity.firewall.kernelBanListUnavailable')}
                  message={t('xwhmSecurity.firewall.connectHostAgentInspectUnban')}
                  onRefresh={() => void loadData()}
                />
              ),
          },
          {
            value: 'policy',
            label: t('xwhmSecurity.firewall.policyPrefixLists'),
            content: (
              <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
                <Card>
                  <CardHeader
                    title={t('xwhmSecurity.firewall.firewallEnginePolicy')}
                    subtitle={
                      fw?.session.ip
                        ? t('xwhmSecurity.firewall.currentSessionIpIp', { ip: fw.session.ip })
                        : undefined
                    }
                  />
                  <CardBody>
                    <div className="ds-form">
                      <LiveFormNotice form={policyForm} />
                      <Switch
                        checked={enabled}
                        onCheckedChange={setEnabled}
                        label={t('xwhmSecurity.firewall.enableHostFirewallNftables')}
                        description={t('xwhmSecurity.firewall.selflockoutGuardPreservesCurrentPanel')}
                      />
                      <Switch
                        checked={blockPing}
                        onCheckedChange={setBlockPing}
                        label={t('xwhmSecurity.firewall.dropInboundIcmpEchoPing')}
                      />
                    </div>
                  </CardBody>
                  <CardFooter>
                    <Button variant="primary" loading={saving} disabled={rulesLocked} onClick={() => void handleSavePolicy()}>
                      {t('xwhmSecurity.firewall.applyPolicy')}
                    </Button>
                  </CardFooter>
                </Card>

                <Card>
                  <CardHeader
                    title={t('xwhmSecurity.firewall.ipPrefixListRule')}
                    subtitle={t('xwhmSecurity.firewall.uploadNamedCidrListAllow')}
                  />
                  <CardBody>
                    <div className="ds-form">
                      <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                        <Field label={t('xwhmSecurity.firewall.listName')}>
                          {({ id }) => (
                            <Input
                              id={id}
                              value={listName}
                              onChange={(e) => setListName(e.target.value)}
                              technicalLtr
                            />
                          )}
                        </Field>
                        <Field label={t('xwhmSecurity.firewall.ruleAction')}>
                          {({ id }) => (
                            <Select
                              id={id}
                              value={listAction}
                              onValueChange={(v) => setListAction(v as 'allow' | 'deny')}
                              options={[
                                { value: 'allow', label: t('xwhmSecurity.firewall.allow') },
                                { value: 'deny', label: t('xwhmSecurity.firewall.deny') },
                              ]}
                            />
                          )}
                        </Field>
                      </div>
                      <ListTextareaField
                        label={t('xwhmSecurity.firewall.ipv4Ipv6AddressesCidrsOne')}
                        value={listEntriesText}
                        onChange={setListEntriesText}
                        placeholder={joinLineList(['203.0.113.0/24', '2001:db8::/32'])}
                        rows={4}
                      />
                    </div>
                  </CardBody>
                  <CardFooter>
                    <Button variant="secondary" loading={saving} disabled={rulesLocked} onClick={() => void handleSavePrefixList()}>
                      {t('xwhmSecurity.firewall.savePrefixList')}
                    </Button>
                  </CardFooter>
                </Card>
              </div>
            ),
          },
        ]}
      />}

      <Drawer
        open={addOpen}
        onOpenChange={setAddOpen}
        title={t('xwhmSecurity.firewall.addFirewallRule')}
        description={t('xwhmSecurity.firewall.selflockoutChecksVerifyCurrentAdmin')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setAddOpen(false)} disabled={saving}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={saving} disabled={rulesLocked} onClick={() => void handleAddRule()}>
              {t('xwhmSecurity.firewall.addRule')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={t('xwhmSecurity.firewall.ruleKind')}>
            {({ id }) => (
              <Select
                id={id}
                value={ruleKind}
                onValueChange={(v) => setRuleKind(v as 'port' | 'ip')}
                options={[
                  { value: 'port', label: t('xwhmSecurity.firewall.portRule') },
                  { value: 'ip', label: t('xwhmSecurity.firewall.ipAddressCidrRule') },
                ]}
              />
            )}
          </Field>
          <Field label={t('xwhmSecurity.firewall.action')}>
            {({ id }) => (
              <Select
                id={id}
                value={ruleAction}
                onValueChange={(v) => setRuleAction(v as 'allow' | 'deny')}
                options={[
                  { value: 'allow', label: t('xwhmSecurity.firewall.allow') },
                  { value: 'deny', label: t('xwhmSecurity.firewall.deny') },
                ]}
              />
            )}
          </Field>
          {ruleKind === 'port' && (
            <Field label={t('xwhmSecurity.firewall.protocol')}>
              {({ id }) => (
                <Select
                  id={id}
                  value={ruleProtocol}
                  onValueChange={(v) => setRuleProtocol(v as 'tcp' | 'udp' | 'both')}
                  options={[
                    { value: 'tcp', label: 'TCP' },
                    { value: 'udp', label: 'UDP' },
                    { value: 'both', label: 'TCP + UDP' },
                  ]}
                />
              )}
            </Field>
          )}
          <Field
            label={t('xwhmSecurity.firewall.portRange')}
            hint={t('xwhmSecurity.firewall.example44380008100')}
            required={ruleKind === 'port'}
            problem={isPortRange(rulePort.trim()) ? null : t('forms.port')}
          >
            {({ id }) => (
              <Input
                id={id}
                value={rulePort}
                onChange={(e) => setRulePort(e.target.value)}
                placeholder={ruleKind === 'port' ? '8080' : t('common.optional')}
                technicalLtr
              />
            )}
          </Field>
          <Field
            label={t('xwhmSecurity.firewall.sourceIpCidr')}
            hint={ruleKind === 'port' ? t('xwhmSecurity.firewall.leaveEmptyAnySource') : undefined}
            required={ruleKind === 'ip'}
            problem={isNetwork(ruleSource.trim()) ? null : t('forms.network')}
          >
            {({ id }) => (
              <Input
                id={id}
                value={ruleSource}
                onChange={(e) => setRuleSource(e.target.value)}
                placeholder="198.51.100.0/24"
                technicalLtr
              />
            )}
          </Field>
          <Field label={t('xwhmSecurity.firewall.comment')}>
            {({ id }) => (
              <Input
                id={id}
                value={ruleComment}
                onChange={(e) => setRuleComment(e.target.value)}
              />
            )}
          </Field>
        </div>
      </Drawer>

      <ConfirmDialog
        reversible
        open={!rulesLocked && Boolean(deleteTarget)}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        title={t('xwhmSecurity.firewall.deleteFirewallRule')}
        description={t('xwhmSecurity.firewall.firewallChangesOnceRuleComes')}
        targetLabel={deleteTarget ? `${deleteTarget.action} ${deleteTarget.port ?? deleteTarget.source ?? deleteTarget.id}` : ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={handleDeleteRule}
      />
    </SecurityPageShell>
  )
}
