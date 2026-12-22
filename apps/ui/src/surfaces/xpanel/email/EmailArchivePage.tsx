import { Archive, Check, Clock, RefreshCw, Settings2 } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Button } from '../../../components/Button.tsx'
import { Form } from '../../../components/Form.tsx'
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
import { useLiveResource } from '../../../lib/live-resource.ts'
import {
  ApplicationBadge,
  EmailPageShell,
  getErrorDetail,
  LtrCode,
} from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'
import './messages.ts'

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
  const { locale, t } = useI18n()
  const { pushToast } = useToast()

  const { data, loading, error: loadError, reload: loadArchive } = useLiveResource(
    signal => apiGet<ArchiveWorkspaceResponse>('/api/account/mailx/archive', { signal }),
    { topics: ['state', 'job'] },
  )
  const error = useMemo(
    () => (loadError ? getErrorDetail(loadError, t('states.errorDefaultBody')) : null),
    [loadError, t],
  )
  const draftRules = useMemo<ArchiveDomainRule[]>(() => (data ? [...data.policy.domains] : []), [data])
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
  // The policy revision when the drawer opened; a concurrent change then gets a 409.
  const [editRevision, setEditRevision] = useState('')

  const commitPolicy = async (nextRules: ArchiveDomainRule[], expectedRevision: string) => {
    if (!data || saving) return
    setSaving(true)
    try {
      await apiPut<ArchiveWorkspaceResponse>('/api/account/mailx/archive', {
        expectedRevision,
        policy: { domains: nextRules },
      })
      await loadArchive()
      pushToast({
        title: t('xpanelEmail.emailArchive.archiveRetentionPolicySaved'),
        tone: 'ok',
      })
      return true
    } catch (err) {
      const msg = getErrorDetail(err, t('states.errorDefaultBody')).message
      setEditError(msg)
      pushToast({ title: t('xpanelEmail.emailArchive.couldNotSaveArchivePolicy'), description: msg, tone: 'bad' })
      return false
    } finally {
      setSaving(false)
    }
  }

  const openConfigureDrawer = (row: ArchiveTableRow) => {
    setEditRevision(data?.revision ?? '')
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
        setEditError(t('xpanelEmail.emailArchive.chooseMailboxDomainStoreArchived'))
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
    const ok = await commitPolicy(nextRules, editRevision)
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
        title: t('xpanelEmail.emailArchive.retentionJobQueued'),
        description: domain,
        tone: 'ok',
      })
    } catch (err) {
      pushToast({
        title: t('xpanelEmail.emailArchive.couldNotStartRetention'),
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
      header: t('xpanelEmail.common.domain'),
      sortValue: row => row.domain,
      mobileRole: 'primary',
      cell: row => <span className="font-medium text-text"><LtrCode>{row.domain}</LtrCode></span>,
    },
    {
      id: 'mailbox',
      header: t('xpanelEmail.emailArchive.archiveDestination'),
      mobileRole: 'secondary',
      cell: row =>
        row.rule ? (
          <div className="space-y-1">
            <LtrCode>{row.rule.mailbox}</LtrCode>
            <div className="flex flex-wrap gap-1.5">
              {row.rule.incoming && <StatusBadge tone="info" label={t('xpanelEmail.emailArchive.incoming')} />}
              {row.rule.outgoing && <StatusBadge tone="info" label={t('xpanelEmail.emailArchive.outgoing')} />}
            </div>
          </div>
        ) : (
          <span className="text-[13px] text-muted">{t('xpanelEmail.emailArchive.notArchived')}</span>
        ),
    },
    {
      id: 'retention',
      header: t('xpanelEmail.emailArchive.retention'),
      numeric: true,
      mobileRole: 'metric',
      cell: row =>
        row.rule ? (
          <span className="tabular-nums text-[13px] font-medium text-text">
            {row.rule.retentionDays === 0
              ? t('xpanelEmail.emailArchive.keepForever')
              : `${formatNumber(row.rule.retentionDays, locale)} ${t('xpanelEmail.emailArchive.days')}`}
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
          <StatusBadge tone="neutral" label={t('xpanelEmail.emailArchive.inactive')} />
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
            {t('xpanelEmail.emailArchive.configure')}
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
              {t('xpanelEmail.emailArchive.runRetention')}
            </Button>
          )}
        </div>
      ),
    },
  ], [data, locale, runningRetentionDomain, t])

  const editChoice = editDomain ? rows.find(r => r.domain === editDomain) : undefined

  return (
    <EmailPageShell
      {...props}
      statusPill={data ? <ApplicationBadge state={data.state} /> : undefined}
      primaryAction={{
        label: t('xpanelEmail.common.reviewApply'),
        icon: <Check className="size-4" />,
        disabled: loading || saving || !data,
        onClick: () => {
          if (data) void commitPolicy(draftRules, data.revision)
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
          onRetry={loadArchive}
        />
      ) : (
        <DataTable
          rows={rows}
          columns={columns}
          getRowId={r => r.domain}
          getRowLabel={r => r.domain}
          searchable
          searchPlaceholder={t('xpanelEmail.common.searchDomains')}
          searchMatcher={(r, q) => r.domain.toLowerCase().includes(q)}
          emptyTitle={t('xpanelEmail.emailArchive.noDomainsAvailableArchiving')}
          emptyDescription={t('xpanelEmail.emailArchive.addDomainMailboxBeforeConfiguring')}
          toolbarExtra={
            data?.updatedAt ? (
              <span className="text-[12px] text-muted tabular-nums" data-ds-ts="true">
                {t('xpanelEmail.common.lastSaved')} <LtrCode>{formatDateTime(data.updatedAt, locale)}</LtrCode>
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
        title={t('xpanelEmail.emailArchive.archiveRetentionPolicy')}
        description={editDomain ?? undefined}
        footer={
          <>
            <Button variant="secondary" onClick={() => setEditDomain(null)} disabled={saving}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" form="archive-domain-form" variant="primary" loading={saving}>
              {t('xpanelEmail.emailArchive.saveApply')}
            </Button>
          </>
        }
      >
        <Form id="archive-domain-form" className="ds-form" onSubmit={e => { void handleSaveDrawer(e) }}>
          <Switch
            checked={editEnabled}
            onCheckedChange={setEditEnabled}
            label={t('xpanelEmail.emailArchive.enableEmailArchivingDomain')}
            disabled={(editChoice?.availableMailboxes.length ?? 0) === 0}
          />

          {(editChoice?.availableMailboxes.length ?? 0) === 0 && (
            <ErrorState
              title={t('xpanelEmail.emailArchive.createLeastOneMailboxDomain')}
            />
          )}

          {editEnabled && (editChoice?.availableMailboxes.length ?? 0) > 0 && (
            <>
              <Field label={t('xpanelEmail.emailArchive.archiveMailbox')} required>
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
                label={t('xpanelEmail.emailArchive.archiveIncomingMail')}
              />

              <Switch
                checked={editOutgoing}
                onCheckedChange={setEditOutgoing}
                label={t('xpanelEmail.emailArchive.archiveOutgoingMail')}
              />

              <Field
                label={t('xpanelEmail.emailArchive.retentionPeriodDays')}
                hint={t('xpanelEmail.emailArchive.use0KeepArchivedMessages')}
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
        </Form>
      </Drawer>
    </EmailPageShell>
  )
}
