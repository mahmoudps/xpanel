import { Archive, Check, Clock, RefreshCw, Settings2 } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { Button } from '../../../components/Button.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import {
  ApplicationBadge,
  EmailPageShell,
  getErrorDetail,
  LtrCode,
  useEmailTx,
} from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'

interface ArchiveDomainRule {
  readonly domain: string
  readonly mailbox: string
  readonly incoming: boolean
  readonly outgoing: boolean
  readonly retentionDays: number
}

interface ArchiveChoice {
  readonly domain: string
  readonly mailboxes: readonly string[]
}

interface ArchiveObservedRow {
  readonly domain: string
  readonly admission: string | null
  readonly conflicts: readonly string[]
}

interface ArchiveWorkspaceResponse {
  readonly saved: boolean
  readonly revision: string
  readonly choices: readonly ArchiveChoice[]
  readonly policy: { readonly domains: readonly ArchiveDomainRule[] }
  readonly updatedAt: string | null
  readonly host: string
  readonly observedAt: string | null
  readonly state: string
  readonly rows: readonly ArchiveObservedRow[]
  readonly capabilities: { readonly retentionJobs: boolean }
}

interface ArchiveTableRow {
  readonly domain: string
  readonly availableMailboxes: readonly string[]
  readonly rule: ArchiveDomainRule | null
  readonly admission: string | null
  readonly conflicts: readonly string[]
}

export function EmailArchivePage(props: WorkspacePageProps) {
  const { t } = useI18n()
  const { locale, tx } = useEmailTx()
  const { pushToast } = useToast()

  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [data, setData] = useState<ArchiveWorkspaceResponse | null>(null)
  const [draftRules, setDraftRules] = useState<ArchiveDomainRule[]>([])
  const [saving, setSaving] = useState(false)
  const [runningRetentionDomain, setRunningRetentionDomain] = useState<string | null>(null)

  // Configure domain archive drawer
  const [editDomain, setEditDomain] = useState<string | null>(null)
  const [editEnabled, setEditEnabled] = useState(true)
  const [editMailbox, setEditMailbox] = useState('')
  const [editIncoming, setEditIncoming] = useState(true)
  const [editOutgoing, setEditOutgoing] = useState(true)
  const [editRetentionDays, setEditRetentionDays] = useState('365')
  const [editError, setEditError] = useState<string | null>(null)

  const loadArchive = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const res = await apiGet<ArchiveWorkspaceResponse>('/api/account/mailx/archive')
      setData(res)
      setDraftRules([...res.policy.domains])
    } catch (err) {
      setError(getErrorDetail(err, t('states.errorDefaultBody')))
    } finally {
      setLoading(false)
    }
  }, [t])

  useEffect(() => {
    void loadArchive()
  }, [loadArchive])

  const commitPolicy = async (nextRules: ArchiveDomainRule[]) => {
    if (!data || saving) return
    setSaving(true)
    try {
      const res = await apiPut<ArchiveWorkspaceResponse>('/api/account/mailx/archive', {
        expectedRevision: data.revision,
        policy: { domains: nextRules },
      })
      setData(res)
      setDraftRules([...res.policy.domains])
      pushToast({
        title: tx('Archive retention policy saved', 'تم حفظ سياسة الأرشفة والاحتفاظ'),
        tone: 'ok',
      })
      return true
    } catch (err) {
      const msg = getErrorDetail(err, t('states.errorDefaultBody')).message
      setEditError(msg)
      pushToast({ title: tx('Could not save archive policy', 'تعذر حفظ سياسة الأرشفة'), description: msg, tone: 'bad' })
      return false
    } finally {
      setSaving(false)
    }
  }

  const openConfigureDrawer = (row: ArchiveTableRow) => {
    setEditDomain(row.domain)
    setEditError(null)
    if (row.rule) {
      setEditEnabled(true)
      setEditMailbox(row.rule.mailbox)
      setEditIncoming(row.rule.incoming)
      setEditOutgoing(row.rule.outgoing)
      setEditRetentionDays(String(row.rule.retentionDays))
    } else {
      setEditEnabled(row.availableMailboxes.length > 0)
      setEditMailbox(row.availableMailboxes[0] ?? '')
      setEditIncoming(true)
      setEditOutgoing(true)
      setEditRetentionDays('365')
    }
  }

  const handleSaveDrawer = async (e: React.FormEvent) => {
    e.preventDefault()
    if (!editDomain) return
    setEditError(null)
    let nextRules: ArchiveDomainRule[]
    if (!editEnabled) {
      nextRules = draftRules.filter(r => r.domain !== editDomain)
    } else {
      if (!editMailbox) {
        setEditError(tx('Choose a mailbox on this domain to store archived copies.', 'اختر صندوق بريد على هذا النطاق لتخزين النسخ المؤرشفة.'))
        return
      }
      const days = Math.min(3650, Math.max(0, Math.round(Number(editRetentionDays) || 0)))
      const nextRule: ArchiveDomainRule = {
        domain: editDomain,
        mailbox: editMailbox,
        incoming: editIncoming,
        outgoing: editOutgoing,
        retentionDays: days,
      }
      nextRules = [...draftRules.filter(r => r.domain !== editDomain), nextRule]
    }
    const ok = await commitPolicy(nextRules)
    if (ok) setEditDomain(null)
  }

  const handleRunRetention = async (domain: string) => {
    if (!data) return
    setRunningRetentionDomain(domain)
    try {
      await apiPost('/api/account/mailx/archive/retention', {
        domain,
        expectedRevision: data.revision,
      })
      pushToast({
        title: tx('Retention job queued', 'تمت جدولة مهمة الاحتفاظ'),
        description: domain,
        tone: 'ok',
      })
    } catch (err) {
      pushToast({
        title: tx('Could not start retention', 'تعذر بدء مهمة الاحتفاظ'),
        description: getErrorDetail(err, t('states.errorDefaultBody')).message,
        tone: 'bad',
      })
    } finally {
      setRunningRetentionDomain(null)
    }
  }

  const rows = useMemo<ArchiveTableRow[]>(() => {
    if (!data) return []
    const observedMap = new Map(data.rows.map(r => [r.domain, r]))
    return data.choices.map(choice => {
      const rule = draftRules.find(r => r.domain === choice.domain) ?? null
      const obs = observedMap.get(choice.domain)
      return {
        domain: choice.domain,
        availableMailboxes: choice.mailboxes,
        rule,
        admission: obs?.admission ?? null,
        conflicts: obs?.conflicts ?? [],
      }
    })
  }, [data, draftRules])

  const columns = useMemo<DataTableColumn<ArchiveTableRow>[]>(() => [
    {
      id: 'domain',
      header: tx('Domain', 'النطاق'),
      sortValue: row => row.domain,
      mobileRole: 'primary',
      cell: row => <span className="font-medium text-text"><LtrCode>{row.domain}</LtrCode></span>,
    },
    {
      id: 'mailbox',
      header: tx('Archive destination', 'وجهة الأرشفة'),
      mobileRole: 'secondary',
      cell: row =>
        row.rule ? (
          <div className="space-y-1">
            <LtrCode>{row.rule.mailbox}</LtrCode>
            <div className="flex flex-wrap gap-1.5">
              {row.rule.incoming && <StatusBadge tone="info" label={tx('Incoming', 'الوارد')} />}
              {row.rule.outgoing && <StatusBadge tone="info" label={tx('Outgoing', 'الصادر')} />}
            </div>
          </div>
        ) : (
          <span className="text-[13px] text-muted">{tx('Not archived', 'غير مؤرشف')}</span>
        ),
    },
    {
      id: 'retention',
      header: tx('Retention', 'الاحتفاظ'),
      numeric: true,
      mobileRole: 'metric',
      cell: row =>
        row.rule ? (
          <span className="tabular-nums text-[13px] font-medium text-text">
            {row.rule.retentionDays === 0
              ? tx('Keep forever', 'الاحتفاظ دائماً')
              : `${formatNumber(row.rule.retentionDays, locale)} ${tx('days', 'يوم')}`}
          </span>
        ) : (
          <span className="text-muted">—</span>
        ),
    },
    {
      id: 'status',
      header: t('common.status'),
      cell: row =>
        row.rule ? (
          <ApplicationBadge state={row.admission ?? data?.state ?? 'pending'} />
        ) : (
          <StatusBadge tone="neutral" label={tx('Inactive', 'غير مفعّل')} />
        ),
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <div className="flex flex-wrap items-center justify-end gap-2">
          <Button
            variant="secondary"
            size="sm"
            leadingIcon={<Settings2 className="size-3.5" />}
            onClick={() => openConfigureDrawer(row)}
          >
            {tx('Configure', 'إعداد')}
          </Button>
          {row.rule && row.rule.retentionDays > 0 && (
            <Button
              variant="ghost"
              size="sm"
              leadingIcon={<Clock className="size-3.5" />}
              disabled={!data?.capabilities.retentionJobs}
              loading={runningRetentionDomain === row.domain}
              onClick={() => { void handleRunRetention(row.domain) }}
            >
              {tx('Run retention', 'تشغيل الاحتفاظ')}
            </Button>
          )}
        </div>
      ),
    },
  ], [data, locale, runningRetentionDomain, t, tx])

  const editChoice = editDomain ? rows.find(r => r.domain === editDomain) : undefined

  return (
    <EmailPageShell
      {...props}
      statusPill={data ? <ApplicationBadge state={data.state} /> : undefined}
      primaryAction={{
        label: props.page.primaryAction ?? tx('Review & apply', 'مراجعة وتطبيق'),
        icon: <Check className="size-4" />,
        disabled: loading || saving || !data,
        onClick: () => {
          void commitPolicy(draftRules)
        },
      }}
      secondaryActions={[
        {
          id: 'refresh',
          label: t('common.refresh'),
          icon: <RefreshCw className="size-4" />,
          onSelect: () => {
            void loadArchive()
          },
        },
      ]}
    >
      {loading ? (
        <TableSkeleton rows={4} columns={5} />
      ) : error ? (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={() => {
            void loadArchive()
          }}
        />
      ) : (
        <DataTable
          rows={rows}
          columns={columns}
          getRowId={r => r.domain}
          getRowLabel={r => r.domain}
          searchable
          searchPlaceholder={tx('Search domains...', 'ابحث في النطاقات...')}
          searchMatcher={(r, q) => r.domain.toLowerCase().includes(q)}
          emptyTitle={tx('No domains available for archiving', 'لا توجد نطاقات متاحة للأرشفة')}
          emptyDescription={tx('Add a domain and mailbox before configuring email archiving.', 'أضف نطاقاً وصندوق بريد قبل إعداد الأرشفة.')}
          toolbarExtra={
            data?.updatedAt ? (
              <span className="text-[12px] text-muted tabular-nums" data-ds-ts="true">
                {tx('Last saved:', 'آخر حفظ:')} <LtrCode>{formatDateTime(data.updatedAt, locale)}</LtrCode>
              </span>
            ) : undefined
          }
        />
      )}

      {/* Configure Domain Archive Drawer */}
      <Drawer
        open={Boolean(editDomain)}
        onOpenChange={(open) => {
          if (!open) setEditDomain(null)
        }}
        title={tx('Archive & retention policy', 'سياسة الأرشفة والاحتفاظ')}
        description={editDomain ?? undefined}
        footer={
          <>
            <Button variant="secondary" onClick={() => setEditDomain(null)} disabled={saving}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" form="archive-domain-form" variant="primary" loading={saving}>
              {tx('Save & apply', 'حفظ وتطبيق')}
            </Button>
          </>
        }
      >
        <form id="archive-domain-form" className="ds-form" onSubmit={e => { void handleSaveDrawer(e) }}>
          <Switch
            checked={editEnabled}
            onCheckedChange={setEditEnabled}
            label={tx('Enable email archiving for this domain', 'تفعيل أرشفة البريد لهذا النطاق')}
            disabled={(editChoice?.availableMailboxes.length ?? 0) === 0}
          />

          {(editChoice?.availableMailboxes.length ?? 0) === 0 && (
            <ErrorState
              message={tx(
                'Create at least one mailbox on this domain to receive archived messages.',
                'أنشئ صندوق بريد واحد على الأقل على هذا النطاق لاستقبال النسخ المؤرشفة.',
              )}
            />
          )}

          {editEnabled && (editChoice?.availableMailboxes.length ?? 0) > 0 && (
            <>
              <Field label={tx('Archive mailbox', 'صندوق الأرشيف')} required>
                {({ id }) => (
                  <Select
                    id={id}
                    value={editMailbox}
                    onValueChange={setEditMailbox}
                    options={(editChoice?.availableMailboxes ?? []).map(mb => ({ value: mb, label: mb }))}
                  />
                )}
              </Field>

              <Switch
                checked={editIncoming}
                onCheckedChange={setEditIncoming}
                label={tx('Archive incoming mail', 'أرشفة البريد الوارد')}
              />

              <Switch
                checked={editOutgoing}
                onCheckedChange={setEditOutgoing}
                label={tx('Archive outgoing mail', 'أرشفة البريد الصادر')}
              />

              <Field
                label={tx('Retention period (days)', 'فترة الاحتفاظ (بالأيام)')}
                hint={tx('Use 0 to keep archived messages indefinitely (max 3650 days).', 'استخدم 0 للاحتفاظ بالرسائل دون انتهاء (الحد الأقصى 3650 يوماً).')}
              >
                {({ id }) => (
                  <div className="flex items-center gap-2">
                    <Archive className="size-4 text-muted shrink-0" aria-hidden="true" />
                    <Input
                      id={id}
                      type="number"
                      min={0}
                      max={3650}
                      step={1}
                      technicalLtr
                      value={editRetentionDays}
                      onChange={e => setEditRetentionDays(e.target.value)}
                      required
                    />
                  </div>
                )}
              </Field>
            </>
          )}
          {editError && <ErrorState message={editError} />}
        </form>
      </Drawer>
    </EmailPageShell>
  )
}
