import { CheckCircle2, Eye, Inbox, RefreshCw, ShieldAlert, Trash2 } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import { Button } from '../../../components/Button.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableBulkAction, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { EmptyState } from '../../../components/EmptyState.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatBytes, formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import {
  EmailPageShell,
  getErrorDetail,
  LtrCode,
} from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'
import './messages.ts'

interface QuarantineLocator {
  readonly mailboxGuid: string
  readonly uidValidity: number
  readonly uid: number
  readonly messageGuid: string
}

interface QuarantineMessage {
  readonly locator: QuarantineLocator
  readonly revision: string
  readonly from: string
  readonly to: string
  readonly subject: string
  readonly receivedAt: string | null
  readonly heldAt: string | null
  readonly sizeBytes: number
  readonly score: number | null
  readonly reason: string
  readonly headers: string
  readonly releaseEligible: boolean
}

interface QuarantineReadResponse {
  readonly context: {
    readonly accountId: string
    readonly mailbox: string | null
    readonly mailboxes: readonly string[]
  }
  readonly quarantine:
    | {
        readonly state: 'available'
        readonly revision: string
        readonly messages: readonly QuarantineMessage[]
        readonly totalMessages: number
        readonly nextBeforeUid: number | null
        readonly source: { readonly kind: string; readonly folder: string; readonly observedAt: string }
        readonly policy: { readonly retentionDays: number }
      }
    | {
        readonly state: 'unavailable'
        readonly reason: string
      }
}

export function SpamQuarantinePage(props: WorkspacePageProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()

  const [mailboxChoice, setMailboxChoice] = useState<string>('')
  const [beforeUid, setBeforeUid] = useState<number | null>(null)
  const [inspectMsg, setInspectMsg] = useState<QuarantineMessage | null>(null)
  const [deleteTarget, setDeleteTarget] = useState<QuarantineMessage | null>(null)
  const [actionBusyUid, setActionBusyUid] = useState<number | null>(null)

  const { data, loading, error: loadError, reload } = useLiveResource(async (signal) => {
    const params = new URLSearchParams()
    if (mailboxChoice) params.set('mailbox', mailboxChoice)
    if (beforeUid) params.set('beforeUid', String(beforeUid))
    const query = params.toString()
    return apiGet<QuarantineReadResponse>(`/api/mail/quarantine${query ? `?${query}` : ''}`, { signal })
  }, { topics: ['state', 'job'], deps: [mailboxChoice, beforeUid] })
  const error = useMemo(
    () => (loadError ? getErrorDetail(loadError, t('states.errorDefaultBody')) : null),
    [loadError, t],
  )
  const mailboxes = useMemo(() => (data ? [...data.context.mailboxes] : []), [data])
  const selectedMailbox = data?.context.mailbox ?? ''
  const available = data?.quarantine.state === 'available' ? data.quarantine : null
  const quarantineState: 'available' | 'unavailable' = available ? 'available' : 'unavailable'
  const unavailableReason = data && data.quarantine.state !== 'available' ? data.quarantine.reason : ''
  const revision = available?.revision ?? ''
  const messages = useMemo<QuarantineMessage[]>(() => (available ? [...available.messages] : []), [available])
  const nextBeforeUid = available?.nextBeforeUid ?? null

  const loadQuarantine = useCallback(async (mb: string, cursor?: number | null) => {
    if (mb !== selectedMailbox) setMailboxChoice(mb)
    setBeforeUid(cursor ?? null)
    await reload()
  }, [reload, selectedMailbox])

  const handleRelease = useCallback(async (msg: QuarantineMessage) => {
    if (!selectedMailbox) return
    setActionBusyUid(msg.locator.uid)
    try {
      await apiPost('/api/mail/quarantine/release', {
        mailbox: selectedMailbox,
        locator: msg.locator,
        expectedRevision: msg.revision,
      })
      pushToast({
        title: t('xpanelEmail.spamQuarantine.messageReleasedInbox'),
        description: msg.subject || msg.from,
        tone: 'ok',
      })
      if (inspectMsg?.locator.uid === msg.locator.uid) setInspectMsg(null)
      await loadQuarantine(selectedMailbox, beforeUid)
    } catch (err) {
      pushToast({
        title: t('xpanelEmail.spamQuarantine.releaseFailed'),
        description: getErrorDetail(err, t('states.errorDefaultBody')).message,
        tone: 'bad',
      })
    } finally {
      setActionBusyUid(null)
    }
  }, [beforeUid, inspectMsg, loadQuarantine, pushToast, selectedMailbox, t])

  const handleDelete = useCallback(async (msg: QuarantineMessage) => {
    if (!selectedMailbox) return
    await apiPost('/api/mail/quarantine/delete', {
      mailbox: selectedMailbox,
      locator: msg.locator,
      expectedRevision: msg.revision,
    })
    pushToast({
      title: t('xpanelEmail.spamQuarantine.quarantinedMessageDeleted'),
      description: msg.subject || msg.from,
      tone: 'ok',
    })
    if (inspectMsg?.locator.uid === msg.locator.uid) setInspectMsg(null)
    await loadQuarantine(selectedMailbox, beforeUid)
  }, [beforeUid, inspectMsg, loadQuarantine, pushToast, selectedMailbox, t])

  const handleExpireWindow = async () => {
    if (!selectedMailbox || !revision) return
    try {
      await apiPost('/api/mail/quarantine/expire', {
        mailbox: selectedMailbox,
        expectedRevision: revision,
        ...(beforeUid ? { beforeUid } : {}),
      })
      pushToast({ title: t('xpanelEmail.spamQuarantine.expiredQuarantineItemsPurged'), tone: 'ok' })
      await loadQuarantine(selectedMailbox, null)
    } catch (err) {
      pushToast({
        title: t('xpanelEmail.spamQuarantine.couldNotExpireMessages'),
        description: getErrorDetail(err, t('states.errorDefaultBody')).message,
        tone: 'bad',
      })
    }
  }

  const bulkActions = useMemo<DataTableBulkAction<QuarantineMessage>[]>(() => [
    {
      id: 'release',
      label: t('xpanelEmail.spamQuarantine.releaseSelected'),
      onAction: (selected) => {
        void (async () => {
          for (const msg of selected) {
            if (msg.releaseEligible) {
              await handleRelease(msg)
            }
          }
        })()
      },
    },
    {
      id: 'delete',
      label: t('common.delete'),
      variant: 'danger',
      onAction: (selected) => {
        void (async () => {
          for (const msg of selected) {
            await handleDelete(msg)
          }
        })()
      },
    },
  ], [handleDelete, handleRelease, t])

  const columns = useMemo<DataTableColumn<QuarantineMessage>[]>(() => [
    {
      id: 'message',
      header: t('xpanelEmail.spamQuarantine.senderSubject'),
      sortValue: row => row.subject || row.from,
      mobileRole: 'primary',
      cell: row => (
        <div className="min-w-0 space-y-0.5">
          <div className="font-medium text-text truncate">{row.subject || t('xpanelEmail.common.noSubject')}</div>
          <div className="text-[12px] text-muted truncate"><LtrCode>{row.from}</LtrCode></div>
        </div>
      ),
    },
    {
      id: 'score',
      header: t('xpanelEmail.spamQuarantine.spamScore'),
      numeric: true,
      sortValue: row => row.score ?? 0,
      mobileRole: 'metric',
      cell: row =>
        row.score !== null ? (
          <StatusBadge
            tone={row.score >= 10 ? 'bad' : 'warn'}
            label={formatNumber(row.score, locale, { maximumFractionDigits: 1 })}
          />
        ) : (
          <span className="text-muted">—</span>
        ),
    },
    {
      id: 'heldAt',
      header: t('xpanelEmail.spamQuarantine.held'),
      sortValue: row => row.heldAt ?? row.receivedAt ?? '',
      mobileRole: 'secondary',
      cell: row => (
        <span className="text-[13px] text-muted tabular-nums" data-ds-ts="true">
          <LtrCode>{formatDateTime(row.heldAt ?? row.receivedAt, locale)}</LtrCode>
        </span>
      ),
    },
    {
      id: 'size',
      header: t('xpanelEmail.spamQuarantine.size'),
      numeric: true,
      mobileRole: 'metric',
      sortValue: row => row.sizeBytes,
      cell: row => (
        <span className="text-[13px] text-text-2 tabular-nums">
          <LtrCode>{formatBytes(row.sizeBytes, locale)}</LtrCode>
        </span>
      ),
    },
  ], [locale, t])

  const rowActions: readonly RowAction<QuarantineMessage>[] = [
    {
      id: 'release',
      action: row => (
        <Button
          variant="secondary"
          size="sm"
          leadingIcon={<CheckCircle2 className="size-3.5" />}
          disabled={!row.releaseEligible}
          loading={actionBusyUid === row.locator.uid}
          onClick={() => { void handleRelease(row) }}
        >
          {t('xpanelEmail.spamQuarantine.release')}
        </Button>
      ),
    },
    {
      id: 'inspect',
      action: row => (
        <Button
          variant="ghost"
          size="sm"
          leadingIcon={<Eye className="size-3.5" />}
          onClick={() => setInspectMsg(row)}
        >
          {t('xpanelEmail.spamQuarantine.inspect')}
        </Button>
      ),
    },
    {
      id: 'delete',
      action: row => (
        <Button
          variant="ghost"
          size="sm"
          iconOnly
          aria-label={t('common.delete')}
          onClick={() => setDeleteTarget(row)}
        >
          <Trash2 className="size-4 text-bad" />
        </Button>
      ),
    },
  ]

  return (
    <EmailPageShell
      {...props}
      statusPill={
        <StatusBadge
          tone={quarantineState === 'available' ? 'ok' : 'warn'}
          label={quarantineState === 'available' ? t('states.verified') : t('states.hostGated')}
        />
      }
      primaryAction={{
        label: t('common.refresh'),
        icon: <RefreshCw className="size-4" />,
        onClick: () => {
          void loadQuarantine(selectedMailbox, beforeUid)
        },
      }}
      secondaryActions={
        quarantineState === 'available'
          ? [
              {
                id: 'expire',
                label: t('xpanelEmail.spamQuarantine.purgeExpiredWindow'),
                icon: <ShieldAlert className="size-4" />,
                onSelect: () => {
                  void handleExpireWindow()
                },
              },
            ]
          : undefined
      }
    >
      {loading ? (
        <TableSkeleton rows={5} columns={5} />
      ) : error ? (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={() => loadQuarantine(selectedMailbox, beforeUid)}
        />
      ) : quarantineState === 'unavailable' ? (
        <EmptyState
          icon={<Inbox className="size-5" />}
          title={
            unavailableReason === 'no_mailboxes'
              ? t('xpanelEmail.spamQuarantine.noEmailAccountsFound')
              : t('xpanelEmail.spamQuarantine.quarantineSourceUnavailable')
          }
          description={
            unavailableReason === 'no_mailboxes'
              ? t('xpanelEmail.spamQuarantine.createEmailAccountBeforeInspecting')
              : t('xpanelEmail.spamQuarantine.nativeDovecotQuarantineInspectionRequires')
          }
          action={
            <Button variant="secondary" size="sm" onClick={() => { void loadQuarantine(selectedMailbox) }}>
              {t('common.retry')}
            </Button>
          }
        />
      ) : (
        <DataTable
          rows={messages}
          columns={columns}
          rowActions={rowActions}
          getRowId={r => `${r.locator.uidValidity}:${r.locator.uid}:${r.locator.messageGuid}`}
          getRowLabel={r => r.subject || r.from}
          selectable
          bulkActions={bulkActions}
          searchable
          searchPlaceholder={t('xpanelEmail.spamQuarantine.searchSenderSubject')}
          searchMatcher={(r, q) =>
            r.from.toLowerCase().includes(q) || r.subject.toLowerCase().includes(q)
          }
          emptyTitle={t('xpanelEmail.spamQuarantine.quarantineClear')}
          emptyDescription={t('xpanelEmail.spamQuarantine.noHeldSpamMessagesFound')}
          toolbarExtra={
            <div className="flex flex-wrap items-center gap-2">
              {mailboxes.length > 0 && (
                <Select
                  ariaLabel={t('xpanelEmail.common.mailbox')}
                  value={selectedMailbox}
                  onValueChange={(nextMb) => {
                    setBeforeUid(null)
                    void loadQuarantine(nextMb, null)
                  }}
                  options={mailboxes.map(mb => ({ value: mb, label: mb }))}
                  className="min-w-[210px]"
                />
              )}
              {nextBeforeUid !== null && (
                <Button
                  variant="secondary"
                  size="sm"
                  onClick={() => {
                    setBeforeUid(nextBeforeUid)
                    void loadQuarantine(selectedMailbox, nextBeforeUid)
                  }}
                >
                  {t('xpanelEmail.spamQuarantine.olderMessages')}
                </Button>
              )}
              {beforeUid !== null && (
                <Button
                  variant="ghost"
                  size="sm"
                  onClick={() => {
                    setBeforeUid(null)
                    void loadQuarantine(selectedMailbox, null)
                  }}
                >
                  {t('xpanelEmail.spamQuarantine.newest')}
                </Button>
              )}
            </div>
          }
        />
      )}

      {/* Inspect Headers Drawer */}
      <Drawer
        open={Boolean(inspectMsg)}
        onOpenChange={(open) => {
          if (!open) setInspectMsg(null)
        }}
        title={t('xpanelEmail.spamQuarantine.quarantinedMessageReview')}
        description={inspectMsg?.from}
        footer={
          inspectMsg ? (
            <>
              <Button
                variant="danger"
                onClick={() => setDeleteTarget(inspectMsg)}
              >
                {t('common.delete')}
              </Button>
              <Button
                variant="primary"
                disabled={!inspectMsg.releaseEligible}
                loading={actionBusyUid === inspectMsg.locator.uid}
                onClick={() => { void handleRelease(inspectMsg) }}
              >
                {t('xpanelEmail.spamQuarantine.releaseInbox')}
              </Button>
            </>
          ) : undefined
        }
      >
        {inspectMsg && (
          <div className="space-y-4">
            <div className="space-y-2 rounded-control border border-line bg-subtle p-3 text-[13px]">
              <div><span className="text-muted">{t('xpanelEmail.spamQuarantine.from')}</span> <LtrCode>{inspectMsg.from}</LtrCode></div>
              <div><span className="text-muted">{t('xpanelEmail.spamQuarantine.to')}</span> <LtrCode>{inspectMsg.to}</LtrCode></div>
              <div><span className="text-muted">{t('xpanelEmail.spamQuarantine.subject')}</span> {inspectMsg.subject || '—'}</div>
              <div><span className="text-muted">{t('xpanelEmail.spamQuarantine.reason')}</span> {inspectMsg.reason}</div>
            </div>
            <div className="space-y-1.5">
              <p className="text-[13px] font-semibold text-text">{t('xpanelEmail.spamQuarantine.rawHeaders')}</p>
              <pre
                tabIndex={0}
                dir="ltr"
                className="rounded-control bg-code text-code-text p-3 text-[12px] leading-[18px] font-mono overflow-x-auto max-h-80"
              >
                <LtrCode>{inspectMsg.headers}</LtrCode>
              </pre>
            </div>
          </div>
        )}
      </Drawer>

      {/* Confirm Delete */}
      <ConfirmDialog
        reversible={false}
        open={Boolean(deleteTarget)}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        title={t('xpanelEmail.spamQuarantine.deleteQuarantinedMessage')}
        description={t('xpanelEmail.spamQuarantine.heldMessageDeletedNeverDelivered')}
        targetLabel={deleteTarget ? `${deleteTarget.from} — ${deleteTarget.subject || '(no subject)'}` : ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!deleteTarget) return
          await handleDelete(deleteTarget)
        }}
      />
    </EmailPageShell>
  )
}
