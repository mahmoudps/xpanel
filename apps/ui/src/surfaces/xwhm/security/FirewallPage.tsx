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
  StatusBadge,
  Switch,
  Tabs,
  useToast,
  type DataTableColumn,
  type StatusTone,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { formatDeadline } from '../../../lib/formatters.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { confirmChange, hasPendingState, useConfirmationWindow, type PendingChange } from './firewall-confirmation.ts'
import { describeApiError, useSecurityText } from './i18n.ts'
import { FirewallImportDialog, StagedRulesCard, type StagedRules } from './FirewallDraft.tsx'
import { HostNoticeCard, joinLineList, ListTextareaField, parseLineList, SecurityPageShell } from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'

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
  readonly blockPing: boolean
  readonly session: { readonly ip: string | null }
  readonly pending: PendingChange | null
  readonly confirmWindowSeconds: number
  readonly staged: StagedRules | null
}

interface FirewallBanEntry {
  readonly address: string
  readonly timeoutSec?: number
}

interface FirewallBansResponse {
  readonly state: 'read' | 'unavailable' | 'not_installed'
  readonly bans?: readonly FirewallBanEntry[]
}

export function FirewallPage(props: WorkspacePageProps) {
  const { locale, t, text, formatNum, formatDur } = useSecurityText()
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
      throw new Error(text('Could not verify the firewall rules.', 'تعذّر التحقق من قواعد الجدار الناري.'))
    }
    return { fw: fwRes.value, bans: bansRes.status === 'fulfilled' ? bansRes.value : null }
  })
  const fw = data?.fw ?? null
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
        throw new Error(text('Refresh to verify the current rules.', 'حدّث الصفحة للتحقق من القواعد الحالية.'))
      }
      pushToast({
        tone: 'ok',
        title: text('Firewall change confirmed', 'تم تأكيد تغيير جدار الحماية'),
      })
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Confirmation could not be verified', 'تعذّر التحقّق من التأكيد'),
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
      const res = await apiPut<FirewallStateResponse>('/api/firewall/policy', {
        enabled,
        blockPing,
        expectedRevision: policyForm.values.revision,
      })
      policyForm.markSaved()
      await loadData()
      pushToast({
        tone: 'warn',
        title: text('Firewall policy applied — confirm within {dur}', 'تم تطبيق سياسة جدار الحماية — أكّد خلال {dur}', {
          dur: formatDur(res.confirmWindowSeconds),
        }),
      })
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Policy update refused', 'تم رفض تحديث السياسة'),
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
      await apiPost<FirewallStateResponse>('/api/firewall/rules', {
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
        title: text('Rule added — confirm to keep active', 'تمت إضافة القاعدة — أكّد للإبقاء عليها نشطة'),
      })
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Rule refused', 'تم رفض القاعدة'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handleDeleteRule = async () => {
    if (rulesLocked || !deleteTarget) return
    await apiDelete<FirewallStateResponse>(`/api/firewall/rules/${encodeURIComponent(deleteTarget.id)}`, {
      expectedRevision: fw.revision,
    })
    await loadData()
    pushToast({
      tone: 'warn',
      title: text('Rule removed — confirm change', 'تمت إزالة القاعدة — أكّد التغيير'),
    })
  }

  const handleMoveRule = async (row: FirewallRule, position: number) => {
    if (rulesLocked) return
    setSaving(true)
    try {
      await apiPost<FirewallStateResponse>(`/api/firewall/rules/${encodeURIComponent(row.id)}/move`, {
        position,
        expectedRevision: fw.revision,
      })
      await loadData()
      pushToast({ tone: 'warn', title: text('Rule moved — confirm change', 'نُقلت القاعدة — أكّد التغيير') })
    } catch (err) {
      pushToast({ tone: 'bad', title: text('Move refused', 'رُفض النقل'), description: describeApiError(err, locale).message })
    } finally {
      setSaving(false)
    }
  }

  const handleUnban = async (addresses: readonly string[]) => {
    if (!addresses.length) return
    setSaving(true)
    try {
      await apiPost('/api/firewall/bans/unban', { addresses })
      pushToast({
        tone: 'ok',
        title: text('Unban submitted', 'تم إرسال فك الحظر'),
        description: addresses.join(', '),
      })
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Unban failed', 'فشل فك الحظر'),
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
      await apiPut<FirewallStateResponse>(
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
        title: text('Prefix list updated', 'تم تحديث قائمة البادئات'),
      })
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Prefix list failed', 'فشل تحديث قائمة البادئات'),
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
        header: text('Rule / Port', 'القاعدة / المنفذ'),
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
                  : text('All ports', 'كل المنافذ')
                : row.kind === 'prefix-list'
                  ? `@${row.list ?? ''}`
                  : row.kind.toUpperCase()
          return (
            <div className="flex flex-col gap-0.5">
              <div className="flex items-center gap-2">
                <span className="font-mono font-semibold text-text">
                  <Bdi>{label}</Bdi>
                </span>
                {isSystem && <StatusBadge tone="info" label={text('System', 'نظامي')} />}
              </div>
              {row.comment && <span className="text-[12px] text-muted">{row.comment}</span>}
            </div>
          )
        },
      },
      {
        id: 'source',
        header: text('Source', 'المصدر'),
        sortValue: (row) => row.source ?? '*',
        mobileRole: 'secondary',
        cell: (row) => (
          <span className="font-mono text-[13px] text-text-2">
            <Bdi>{row.source ?? text('Any', 'أي مصدر')}</Bdi>
          </span>
        ),
      },
      {
        id: 'action',
        header: text('Action', 'الإجراء'),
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
        header: text('Controls', 'التحكم'),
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
                aria-label={text('Move rule up', 'نقل القاعدة لأعلى')}
                onClick={() => void handleMoveRule(row, position - 1)}
              >
                <ArrowUp className="size-4" aria-hidden="true" />
              </Button>
              <Button
                variant="ghost"
                size="sm"
                disabled={rulesLocked || position >= fw.rules.length - 1}
                aria-label={text('Move rule down', 'نقل القاعدة لأسفل')}
                onClick={() => void handleMoveRule(row, position + 1)}
              >
                <ArrowDown className="size-4" aria-hidden="true" />
              </Button>
              <Button
                variant="ghost"
                size="sm"
                disabled={isSystem || rulesLocked}
                aria-label={text('Delete rule', 'حذف القاعدة')}
                onClick={() => setDeleteTarget(row)}
              >
                <Trash2 className={`size-4 ${isSystem ? 'text-muted' : 'text-bad'}`} aria-hidden="true" />
              </Button>
            </div>
          )
        },
      },
    ],
    [text, rulesLocked, fw],
  )

  const banColumns = useMemo<DataTableColumn<FirewallBanEntry>[]>(
    () => [
      {
        id: 'address',
        header: text('Blocked IP address', 'عنوان IP المحظور'),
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
        header: text('Remaining duration', 'المدة المتبقية'),
        sortValue: (row) => row.timeoutSec ?? 0,
        mobileRole: 'metric',
        cell: (row) =>
          row.timeoutSec !== undefined ? (
            <span className="tabular-nums text-text-2">{formatDur(row.timeoutSec)}</span>
          ) : (
            <span className="text-muted">{text('Permanent', 'دائم')}</span>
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
              disabled={saving}
              leadingIcon={<ShieldOff className="size-3.5" aria-hidden="true" />}
              onClick={() => void handleUnban([row.address])}
            >
              {text('Unban', 'إلغاء الحظر')}
            </Button>
          </div>
        ),
      },
    ],
    [text, formatDur, saving],
  )

  return (
    <SecurityPageShell
      {...props}
      statusPill={
        fw && !stale ? (
          <StatusBadge
            tone={fw.enabled ? 'ok' : 'warn'}
            label={fw.enabled ? text('Active (nftables)', 'نشط (nftables)') : text('Disabled', 'معطّل')}
          />
        ) : <StatusBadge tone="warn" label={text('Unverified', 'لم يُتحقق منها')} />
      }
      loading={loading}
      error={error ?? (stale ? new Error(text('Refresh to verify the current rules.', 'حدّث الصفحة للتحقق من القواعد الحالية.')) : null)}
      onRetry={() => void loadData()}
      primaryAction={{
        label: text('Add rule', 'إضافة قاعدة'),
        icon: <Plus className="size-4" aria-hidden="true" />,
        disabled: rulesLocked,
        onClick: () => setAddOpen(true),
      }}
      secondaryActions={[
        {
          id: 'import',
          label: text('Import ruleset JSON', 'استيراد القواعد JSON'),
          icon: <Upload className="size-4" aria-hidden="true" />,
          disabled: rulesLocked,
          onSelect: () => setImportOpen(true),
        },
        {
          id: 'export',
          label: text('Export ruleset JSON', 'تصدير القواعد JSON'),
          icon: <Download className="size-4" aria-hidden="true" />,
          onSelect: () => {
            window.open('/api/firewall/export', '_blank', 'noopener')
          },
        },
        {
          id: 'refresh',
          label: text('Refresh', 'تحديث'),
          icon: <RefreshCw className="size-4" aria-hidden="true" />,
          onSelect: () => void loadData(),
        },
      ]}
    >
      {pending && !stale && (
        <div className="rounded-card border border-warn-line bg-warn-soft p-4 flex flex-wrap items-center gap-4">
          <div className="min-w-0 grow basis-64 flex flex-col gap-2" role="status">
            <span className="text-[14px] font-semibold text-text">
              {text('Firewall confirmation required', 'مطلوب تأكيد تغيير جدار الحماية')}
            </span>
            <span className="text-[13px] text-text-2" data-ds-ts="true">
              {text('Automatic rollback unless confirmed by', 'تُستعاد الإعدادات السابقة تلقائيًا إذا لم تؤكّد التغيير قبل')}{' '}
              <Bdi>{formatDeadline(pending.deadline)}</Bdi>
            </span>
            {pending.kind === 'rules' && (
              <span className="text-sm">
                {canConfirm
                  ? text('Check connectivity and confirm manually in the same xWHM session that made the change.', 'تحقّق من الاتصال وأكّد التغيير يدويًا من جلسة xWHM التي أجرت التغيير.')
                  : notice}
              </span>
            )}
          </div>
          {pending.kind === 'flood' ? (
            <a className="ds-btn ds-btn--primary" href="/whm/security/flood">
              {text('Review flood limits', 'مراجعة حدود الحماية من الإغراق')}
            </a>
          ) : canConfirm && (
            <Button
              variant="primary"
              size="sm"
              leadingIcon={<CheckCircle2 className="size-4" aria-hidden="true" />}
              loading={saving}
              onClick={() => void handleConfirmPending()}
            >
              {text('Confirm connectivity', 'تأكيد استمرار الاتصال')}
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
            label: text('Firewall rules ({count})', 'قواعد جدار الحماية ({count})', {
              count: formatNum(fw.rules.length),
            }),
            content: (
              <DataTable
                rows={fw.rules}
                toolbarExtra={
                  <a className="ds-btn ds-btn--secondary ds-btn--sm" href="/whm/security/flood">
                    {text('Flood protection', 'الحماية من الإغراق')}
                  </a>
                }
                columns={ruleColumns}
                getRowId={(row) => row.id}
                getRowLabel={(row) => `${row.kind} ${row.port ?? row.source ?? row.id}`}
                searchPlaceholder={text('Search ports, CIDRs, or comments...', 'ابحث بالمنافذ أو العناوين أو التعليقات...')}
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
              ? text('Temporary bans ({count})', 'الحظر المؤقت ({count})', { count: formatNum(bans.bans.length) })
              : text('Temporary bans unavailable', 'تعذّر عرض الحظر المؤقت'),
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
                      label: text('Unban selected', 'إلغاء حظر المحدد'),
                      onAction: (rows) => void handleUnban(rows.map((r) => r.address)),
                    },
                  ]}
                  searchPlaceholder={text('Search banned IPs...', 'ابحث في العناوين المحظورة...')}
                  searchMatcher={(row, q) => row.address.toLowerCase().includes(q)}
                  emptyTitle={text('No active firewall bans', 'لا توجد عناوين محظورة حاليًا')}
                  emptyDescription={text(
                    'Temporary kernel nftables blocks appear here.',
                    'تظهر عناوين الحظر المؤقت على مستوى نواة nftables هنا.',
                  )}
                />
              ) : (
                <HostNoticeCard
                  title={text('Kernel ban list unavailable', 'قائمة الحظر من النواة غير متاحة')}
                  message={text(
                    'Connect the host agent to inspect and unban live nftables block sets.',
                    'قم بتوصيل وكيل المضيف لفحص وإزالة الحظر الحي في nftables.',
                  )}
                  onRefresh={() => void loadData()}
                />
              ),
          },
          {
            value: 'policy',
            label: text('Policy & prefix lists', 'السياسة وقوائم البادئات'),
            content: (
              <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
                <Card>
                  <CardHeader
                    title={text('Firewall engine policy', 'سياسة محرك جدار الحماية')}
                    subtitle={
                      fw?.session.ip
                        ? text('Current session IP: {ip}', 'عنوان الجلسة الحالية: {ip}', { ip: fw.session.ip })
                        : undefined
                    }
                  />
                  <CardBody>
                    <div className="ds-form">
                      <LiveFormNotice form={policyForm} />
                      <Switch
                        checked={enabled}
                        onCheckedChange={setEnabled}
                        label={text('Enable host firewall (nftables)', 'تفعيل جدار الحماية (nftables)')}
                        description={text(
                          'Self-lockout guard preserves your current panel and SSH ports.',
                          'حماية الإغلاق الذاتي تحافظ على منافذ اللوحة وSSH الحالية.',
                        )}
                      />
                      <Switch
                        checked={blockPing}
                        onCheckedChange={setBlockPing}
                        label={text('Drop inbound ICMP echo (ping)', 'رفض طلبات ICMP echo (ping) الواردة')}
                      />
                    </div>
                  </CardBody>
                  <CardFooter>
                    <Button variant="primary" loading={saving} disabled={rulesLocked} onClick={() => void handleSavePolicy()}>
                      {text('Apply policy', 'تطبيق السياسة')}
                    </Button>
                  </CardFooter>
                </Card>

                <Card>
                  <CardHeader
                    title={text('IP prefix list rule', 'قاعدة قائمة بادئات IP')}
                    subtitle={text(
                      'Upload a named CIDR list (allow or deny) applied to nftables sets.',
                      'رفع قائمة عناوين CIDR مسمّاة (سماح أو رفض) وتطبيقها على nftables.',
                    )}
                  />
                  <CardBody>
                    <div className="ds-form">
                      <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                        <Field label={text('List name', 'اسم القائمة')}>
                          {({ id }) => (
                            <Input
                              id={id}
                              value={listName}
                              onChange={(e) => setListName(e.target.value)}
                              technicalLtr
                            />
                          )}
                        </Field>
                        <Field label={text('Rule action', 'إجراء القائمة')}>
                          {({ id }) => (
                            <Select
                              id={id}
                              value={listAction}
                              onValueChange={(v) => setListAction(v as 'allow' | 'deny')}
                              options={[
                                { value: 'allow', label: text('Allow', 'سماح') },
                                { value: 'deny', label: text('Deny', 'رفض') },
                              ]}
                            />
                          )}
                        </Field>
                      </div>
                      <ListTextareaField
                        label={text('IPv4 / IPv6 addresses or CIDRs (one per line)', 'عناوين IPv4/IPv6 أو CIDR (واحد لكل سطر)')}
                        value={listEntriesText}
                        onChange={setListEntriesText}
                        placeholder={joinLineList(['203.0.113.0/24', '2001:db8::/32'])}
                        rows={4}
                      />
                    </div>
                  </CardBody>
                  <CardFooter>
                    <Button variant="secondary" loading={saving} disabled={rulesLocked} onClick={() => void handleSavePrefixList()}>
                      {text('Save prefix list', 'حفظ قائمة البادئات')}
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
        title={text('Add firewall rule', 'إضافة قاعدة جدار حماية')}
        description={text(
          'Self-lockout checks verify your current admin session stays reachable.',
          'تتحقق فحوصات الإغلاق الذاتي من بقاء جلستك الحالية متصلة.',
        )}
        footer={
          <>
            <Button variant="secondary" onClick={() => setAddOpen(false)} disabled={saving}>
              {text('Cancel', 'إلغاء')}
            </Button>
            <Button variant="primary" loading={saving} disabled={rulesLocked} onClick={() => void handleAddRule()}>
              {text('Add rule', 'إضافة القاعدة')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={text('Rule kind', 'نوع القاعدة')}>
            {({ id }) => (
              <Select
                id={id}
                value={ruleKind}
                onValueChange={(v) => setRuleKind(v as 'port' | 'ip')}
                options={[
                  { value: 'port', label: text('Port rule', 'قاعدة منفذ') },
                  { value: 'ip', label: text('IP address / CIDR rule', 'قاعدة عنوان IP / CIDR') },
                ]}
              />
            )}
          </Field>
          <Field label={text('Action', 'الإجراء')}>
            {({ id }) => (
              <Select
                id={id}
                value={ruleAction}
                onValueChange={(v) => setRuleAction(v as 'allow' | 'deny')}
                options={[
                  { value: 'allow', label: text('Allow', 'سماح') },
                  { value: 'deny', label: text('Deny', 'رفض') },
                ]}
              />
            )}
          </Field>
          {ruleKind === 'port' && (
            <Field label={text('Protocol', 'البروتوكول')}>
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
          <Field label={text('Port or range', 'المنفذ أو النطاق')} hint={text('Example: 443 or 8000-8100', 'مثال: 443 أو 8000-8100')}>
            {({ id }) => (
              <Input
                id={id}
                value={rulePort}
                onChange={(e) => setRulePort(e.target.value)}
                placeholder={ruleKind === 'port' ? '8080' : text('Optional', 'اختياري')}
                technicalLtr
              />
            )}
          </Field>
          <Field label={text('Source IP / CIDR', 'عنوان المصدر IP / CIDR')} hint={text('Leave empty for any source.', 'اتركه فارغًا لأي مصدر.')}>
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
          <Field label={text('Comment', 'ملاحظة')}>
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
        title={text('Delete firewall rule', 'حذف قاعدة جدار الحماية')}
        description={text(
          'The firewall changes at once. The rule comes back by itself unless you confirm the connection in time.',
          'يتغير جدار الحماية فورًا. تعود القاعدة تلقائيًا ما لم تؤكّد الاتصال في الوقت المحدد.',
        )}
        targetLabel={deleteTarget ? `${deleteTarget.action} ${deleteTarget.port ?? deleteTarget.source ?? deleteTarget.id}` : ''}
        destructive
        confirmLabel={text('Delete', 'حذف')}
        onConfirm={handleDeleteRule}
      />
    </SecurityPageShell>
  )
}
