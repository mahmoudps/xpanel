import { CheckCircle2, Eye, Inbox, RefreshCw, ShieldAlert, Trash2 } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { Button } from '../../../components/Button.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableBulkAction, type DataTableColumn } from '../../../components/DataTable.tsx'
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
import {
  EmailPageShell,
  getErrorDetail,
  LtrCode,
  useEmailTx,
} from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'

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
  const { t } = useI18n()
  const { locale, tx } = useEmailTx()
  const { pushToast } = useToast()

  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [mailboxes, setMailboxes] = useState<string[]>([])
  const [selectedMailbox, setSelectedMailbox] = useState<string>('')
  const [beforeUid, setBeforeUid] = useState<number | null>(null)
  const [quarantineState, setQuarantineState] = useState<'available' | 'unavailable'>('unavailable')
  const [unavailableReason, setUnavailableReason] = useState<string>('')
  const [revision, setRevision] = useState<string>('')
  const [messages, setMessages] = useState<QuarantineMessage[]>([])
  const [nextBeforeUid, setNextBeforeUid] = useState<number | null>(null)
  const [inspectMsg, setInspectMsg] = useState<QuarantineMessage | null>(null)
  const [deleteTarget, setDeleteTarget] = useState<QuarantineMessage | null>(null)
  const [actionBusyUid, setActionBusyUid] = useState<number | null>(null)

  const loadQuarantine = useCallback(async (mb?: string, cursor?: number | null) => {
    setLoading(true)
    setError(null)
    try {
      const params = new URLSearchParams()
      if (mb) params.set('mailbox', mb)
      if (cursor) params.set('beforeUid', String(cursor))
      const query = params.toString()
      const res = await apiGet<QuarantineReadResponse>(`/api/mail/quarantine${query ? `?${query}` : ''}`)
      setMailboxes([...res.context.mailboxes])
      const activeMb = res.context.mailbox ?? ''
      setSelectedMailbox(activeMb)
      if (res.quarantine.state === 'available') {
        setQuarantineState('available')
        setRevision(res.quarantine.revision)
        setMessages([...res.quarantine.messages])
        setNextBeforeUid(res.quarantine.nextBeforeUid)
        setUnavailableReason('')
      } else {
        setQuarantineState('unavailable')
        setUnavailableReason(res.quarantine.reason)
        setMessages([])
        setNextBeforeUid(null)
      }
    } catch (err) {
      setError(getErrorDetail(err, t('states.errorDefaultBody')))
    } finally {
      setLoading(false)
    }
  }, [t])

  useEffect(() => {
    void loadQuarantine()
  }, [loadQuarantine])

  const handleRelease = useCallback(async (msg: QuarantineMessage) => {
    if (!selectedMailbox || !revision) return
    setActionBusyUid(msg.locator.uid)
    try {
      await apiPost('/api/mail/quarantine/release', {
        mailbox: selectedMailbox,
        locator: msg.locator,
        expectedRevision: revision,
      })
      pushToast({
        title: tx('Message released to Inbox', 'تم تحرير الرسالة إلى الوارد'),
        description: msg.subject || msg.from,
        tone: 'ok',
      })
      if (inspectMsg?.locator.uid === msg.locator.uid) setInspectMsg(null)
      await loadQuarantine(selectedMailbox, beforeUid)
    } catch (err) {
      pushToast({
        title: tx('Release failed', 'فشل التحرير'),
        description: getErrorDetail(err, t('states.errorDefaultBody')).message,
        tone: 'bad',
      })
    } finally {
      setActionBusyUid(null)
    }
  }, [beforeUid, inspectMsg, loadQuarantine, pushToast, revision, selectedMailbox, t, tx])

  const handleDelete = useCallback(async (msg: QuarantineMessage) => {
    if (!selectedMailbox || !revision) return
    await apiPost('/api/mail/quarantine/delete', {
      mailbox: selectedMailbox,
      locator: msg.locator,
      expectedRevision: revision,
    })
    pushToast({
      title: tx('Quarantined message deleted', 'تم حذف الرسالة المحتجزة'),
      description: msg.subject || msg.from,
      tone: 'ok',
    })
    if (inspectMsg?.locator.uid === msg.locator.uid) setInspectMsg(null)
    await loadQuarantine(selectedMailbox, beforeUid)
  }, [beforeUid, inspectMsg, loadQuarantine, pushToast, revision, selectedMailbox, tx])

  const handleExpireWindow = async () => {
    if (!selectedMailbox || !revision) return
    try {
      await apiPost('/api/mail/quarantine/expire', {
        mailbox: selectedMailbox,
        expectedRevision: revision,
        ...(beforeUid ? { beforeUid } : {}),
      })
      pushToast({ title: tx('Expired quarantine items purged', 'تمت إزالة العناصر منتهية الصلاحية'), tone: 'ok' })
      await loadQuarantine(selectedMailbox, null)
    } catch (err) {
      pushToast({
        title: tx('Could not expire messages', 'تعذر إزالة العناصر'),
        description: getErrorDetail(err, t('states.errorDefaultBody')).message,
        tone: 'bad',
      })
    }
  }

  const bulkActions = useMemo<DataTableBulkAction<QuarantineMessage>[]>(() => [
    {
      id: 'release',
      label: tx('Release selected', 'تحرير المحدد'),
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
  ], [handleDelete, handleRelease, t, tx])

  const columns = useMemo<DataTableColumn<QuarantineMessage>[]>(() => [
    {
      id: 'message',
      header: tx('Sender & Subject', 'المرسل والموضوع'),
      sortValue: row => row.subject || row.from,
      mobileRole: 'primary',
      cell: row => (
        <div className="min-w-0 space-y-0.5">
          <div className="font-medium text-text truncate">{row.subject || tx('(No subject)', '(بدون موضوع)')}</div>
          <div className="text-[12px] text-muted truncate"><LtrCode>{row.from}</LtrCode></div>
        </div>
      ),
    },
    {
      id: 'score',
      header: tx('Spam score', 'الدرجة'),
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
      header: tx('Held at', 'وقت الحجز'),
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
      header: tx('Size', 'الحجم'),
      numeric: true,
      sortValue: row => row.sizeBytes,
      cell: row => (
        <span className="text-[13px] text-text-2 tabular-nums">
          <LtrCode>{formatBytes(row.sizeBytes, locale)}</LtrCode>
        </span>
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
            variant="ghost"
            size="sm"
            leadingIcon={<Eye className="size-3.5" />}
            onClick={() => setInspectMsg(row)}
          >
            {tx('Inspect', 'فحص')}
          </Button>
          <Button
            variant="secondary"
            size="sm"
            leadingIcon={<CheckCircle2 className="size-3.5" />}
            disabled={!row.releaseEligible}
            loading={actionBusyUid === row.locator.uid}
            onClick={() => { void handleRelease(row) }}
          >
            {tx('Release', 'تحرير')}
          </Button>
          <Button
            variant="ghost"
            size="sm"
            iconOnly
            aria-label={t('common.delete')}
            onClick={() => setDeleteTarget(row)}
          >
            <Trash2 className="size-4 text-bad" />
          </Button>
        </div>
      ),
    },
  ], [actionBusyUid, handleRelease, locale, t, tx])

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
                label: tx('Purge expired in window', 'إزالة المنتهي صلاحيته'),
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
          onRetry={() => {
            void loadQuarantine(selectedMailbox, beforeUid)
          }}
        />
      ) : quarantineState === 'unavailable' ? (
        <EmptyState
          icon={<Inbox className="size-5" />}
          title={
            unavailableReason === 'no_mailboxes'
              ? tx('No email accounts found', 'لا توجد صناديق بريد')
              : tx('Quarantine source unavailable', 'مصدر الحجر غير متاح')
          }
          description={
            unavailableReason === 'no_mailboxes'
              ? tx('Create an email account before inspecting spam quarantine.', 'أنشئ صندوق بريد قبل فحص الحجر.')
              : tx(
                  'Native Dovecot quarantine inspection requires a connected host mail profile.',
                  'يتطلب فحص الحجر ربط ملف البريد الفعلي على الخادم.',
                )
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
          getRowId={r => `${r.locator.uidValidity}:${r.locator.uid}:${r.locator.messageGuid}`}
          getRowLabel={r => r.subject || r.from}
          selectable
          bulkActions={bulkActions}
          searchable
          searchPlaceholder={tx('Search sender or subject...', 'ابحث بالمرسل أو الموضوع...')}
          searchMatcher={(r, q) =>
            r.from.toLowerCase().includes(q) || r.subject.toLowerCase().includes(q)
          }
          emptyTitle={tx('Quarantine is clear', 'لا توجد رسائل محجوزة')}
          emptyDescription={tx('No held spam messages were found for this mailbox.', 'لم يتم العثور على رسائل محجوزة لهذا الصندوق.')}
          toolbarExtra={
            <div className="flex flex-wrap items-center gap-2">
              {mailboxes.length > 0 && (
                <Select
                  ariaLabel={tx('Mailbox', 'صندوق البريد')}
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
                  {tx('Older messages', 'رسائل أقدم')}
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
                  {tx('Newest', 'الأحدث')}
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
        title={tx('Quarantined message review', 'مراجعة الرسالة المحجوزة')}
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
                {tx('Release to Inbox', 'تحرير إلى الوارد')}
              </Button>
            </>
          ) : undefined
        }
      >
        {inspectMsg && (
          <div className="space-y-4">
            <div className="space-y-2 rounded-control border border-line bg-subtle p-3 text-[13px]">
              <div><span className="text-muted">{tx('From:', 'من:')}</span> <LtrCode>{inspectMsg.from}</LtrCode></div>
              <div><span className="text-muted">{tx('To:', 'إلى:')}</span> <LtrCode>{inspectMsg.to}</LtrCode></div>
              <div><span className="text-muted">{tx('Subject:', 'الموضوع:')}</span> {inspectMsg.subject || '—'}</div>
              <div><span className="text-muted">{tx('Reason:', 'السبب:')}</span> {inspectMsg.reason}</div>
            </div>
            <div className="space-y-1.5">
              <p className="m-0 text-[13px] font-semibold text-text">{tx('Raw headers', 'الترويسات الكاملة')}</p>
              <pre
                tabIndex={0}
                dir="ltr"
                className="m-0 rounded-control bg-code text-code-text p-3 text-[12px] leading-[18px] font-mono overflow-x-auto max-h-80"
              >
                <LtrCode>{inspectMsg.headers}</LtrCode>
              </pre>
            </div>
          </div>
        )}
      </Drawer>

      {/* Confirm Delete */}
      <ConfirmDialog
        open={Boolean(deleteTarget)}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        title={tx('Delete quarantined message', 'حذف الرسالة المحجوزة')}
        description={tx('This permanently deletes the held message from quarantine.', 'سيؤدي هذا إلى حذف الرسالة المحجوزة نهائياً.')}
        targetLabel={deleteTarget ? `${deleteTarget.from} — ${deleteTarget.subject || '(no subject)'}` : undefined}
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
