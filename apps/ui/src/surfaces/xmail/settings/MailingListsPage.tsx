import { KeyRound, ShieldAlert, Trash2, UserPlus } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState, type FormEvent } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import {
  bi,
  formatApiError,
  SettingsLoadError,
  SettingsTableLoading,
  useXmailPageMeta,
  type WorkspacePageProps,
} from './shared.tsx'

interface MailboxMailingListRow {
  readonly id: string
  readonly address: string
  readonly name: string
  readonly revision: string
  readonly subscriptionPolicy: 'open' | 'closed'
  readonly postingPolicy: 'open' | 'members' | 'moderated'
  readonly membership: 'subscribed' | 'not_subscribed' | 'review_required'
  readonly canSubscribe: boolean
  readonly canUnsubscribe: boolean
}

interface MailboxMailingListsView {
  readonly context: { readonly mailbox: string }
  readonly revision: string
  readonly lists: readonly MailboxMailingListRow[]
  readonly application: { readonly status: 'configuration_only'; readonly nativeApplied: false }
}

interface AdminReadResponse {
  readonly address: string
  readonly members: readonly string[]
}

export function MailingListsPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs } = useXmailPageMeta(props)
  const { pushToast } = useToast()

  const [loading, setLoading] = useState(true)
  const [loadError, setLoadError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [view, setView] = useState<MailboxMailingListsView | null>(null)
  const [togglingId, setTogglingId] = useState<string | null>(null)

  // List Admin dialog (using list password)
  const [adminOpen, setAdminOpen] = useState(false)
  const [adminListAddr, setAdminListAddr] = useState('')
  const [adminPassword, setAdminPassword] = useState('')
  const [adminMembers, setAdminMembers] = useState<readonly string[] | null>(null)
  const [newMember, setNewMember] = useState('')
  const [adminBusy, setAdminBusy] = useState(false)
  const [adminError, setAdminError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)

  const loadLists = useCallback(async () => {
    setLoading(true)
    setLoadError(null)
    try {
      const res = await apiGet<MailboxMailingListsView>('/api/webmail/mailing-lists')
      setView(res)
    } catch (err) {
      setLoadError(formatApiError(err, locale))
    } finally {
      setLoading(false)
    }
  }, [locale])

  useEffect(() => {
    void loadLists()
  }, [loadLists])

  const handleToggleSubscription = useCallback(async (row: MailboxMailingListRow, subscribed: boolean) => {
    if (togglingId) return
    setTogglingId(row.id)
    try {
      const updated = await apiPut<MailboxMailingListsView>(
        `/api/webmail/mailing-lists/${encodeURIComponent(row.id)}/subscription`,
        { subscribed, expectedRevision: row.revision },
      )
      setView(updated)
      pushToast({
        title: subscribed
          ? bi(locale, 'Subscribed to mailing list', 'تم الاشتراك في القائمة البريدية')
          : bi(locale, 'Unsubscribed from mailing list', 'تم إلغاء الاشتراك من القائمة البريدية'),
        tone: 'ok',
      })
    } catch (err) {
      pushToast({ title: formatApiError(err, locale).message, tone: 'bad' })
    } finally {
      setTogglingId(null)
    }
  }, [togglingId, locale, pushToast])

  const callListAdmin = async (op: 'read' | 'add' | 'remove', member: string | null) => {
    setAdminBusy(true)
    setAdminError(null)
    try {
      const res = await apiPost<AdminReadResponse>('/api/webmail/mailing-lists/admin', {
        list: adminListAddr.trim().toLowerCase(),
        password: adminPassword,
        op,
        member,
      })
      setAdminMembers(res.members)
      if (op === 'add') {
        setNewMember('')
        pushToast({ title: bi(locale, 'Member added', 'تمت إضافة العضو'), tone: 'ok' })
      } else if (op === 'remove') {
        pushToast({ title: bi(locale, 'Member removed', 'تمت إزالة العضو'), tone: 'ok' })
      }
    } catch (err) {
      setAdminError(formatApiError(err, locale))
    } finally {
      setAdminBusy(false)
    }
  }

  const handleAdminSubmit = async (e: FormEvent) => {
    e.preventDefault()
    if (adminBusy) return
    if (!adminListAddr.trim() || !adminPassword) {
      setAdminError({
        message: bi(locale, 'List address and administrator password are required.', 'عنوان القائمة وكلمة مرور المسؤول مطلوبان.'),
        unknownOutcome: false,
      })
      return
    }
    await callListAdmin('read', null)
  }

  const columns = useMemo<DataTableColumn<MailboxMailingListRow>[]>(() => [
    {
      id: 'name',
      header: bi(locale, 'Mailing list', 'القائمة البريدية'),
      mobileRole: 'primary',
      sortValue: row => row.address,
      cell: row => (
        <div className="space-y-0.5">
          <div className="font-medium text-text">{row.name}</div>
          <Bdi className="font-mono text-[12px] leading-[18px] text-muted">{row.address}</Bdi>
        </div>
      ),
    },
    {
      id: 'policies',
      header: bi(locale, 'Policies', 'السياسات'),
      mobileRole: 'secondary',
      cell: row => (
        <div className="flex flex-wrap items-center gap-2 text-[12px] leading-[18px] text-text-2">
          <span>
            {row.subscriptionPolicy === 'open'
              ? bi(locale, 'Open join', 'انضمام مفتوح')
              : bi(locale, 'Closed join', 'انضمام مغلق')}
          </span>
          <span>·</span>
          <span>
            {row.postingPolicy === 'open'
              ? bi(locale, 'Open posting', 'إرسال مفتوح')
              : row.postingPolicy === 'members'
                ? bi(locale, 'Members only', 'للأعضاء فقط')
                : bi(locale, 'Moderated', 'خاضع للإشراف')}
          </span>
        </div>
      ),
    },
    {
      id: 'membership',
      header: bi(locale, 'Membership', 'العضوية'),
      mobileRole: 'metric',
      sortValue: row => row.membership,
      cell: row => (
        <StatusBadge
          tone={
            row.membership === 'subscribed'
              ? 'ok'
              : row.membership === 'review_required'
                ? 'warn'
                : 'neutral'
          }
          label={
            row.membership === 'subscribed'
              ? bi(locale, 'Subscribed', 'مشترك')
              : row.membership === 'review_required'
                ? bi(locale, 'Review required', 'يتطلب مراجعة')
                : bi(locale, 'Not subscribed', 'غير مشترك')
          }
        />
      ),
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => {
        const busy = togglingId === row.id
        if (row.canUnsubscribe) {
          return (
            <Button
              variant="secondary"
              size="sm"
              loading={busy}
              disabled={Boolean(togglingId)}
              onClick={() => {
                void handleToggleSubscription(row, false)
              }}
            >
              {bi(locale, 'Unsubscribe', 'إلغاء الاشتراك')}
            </Button>
          )
        }
        if (row.canSubscribe) {
          return (
            <Button
              variant="primary"
              size="sm"
              loading={busy}
              disabled={Boolean(togglingId)}
              onClick={() => {
                void handleToggleSubscription(row, true)
              }}
            >
              {bi(locale, 'Subscribe', 'اشتراك')}
            </Button>
          )
        }
        return <span className="text-[12px] text-muted">—</span>
      },
    },
  ], [locale, t, togglingId, handleToggleSubscription])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          view ? (
            <StatusBadge
              tone="info"
              label={bi(locale, 'Configuration only', 'إعدادات فقط')}
            />
          ) : undefined
        }
        secondaryActions={[
          {
            id: 'list-admin',
            label: bi(locale, 'Manage list with password', 'إدارة قائمة بكلمة المرور'),
            icon: <KeyRound className="size-4" />,
            onSelect: () => {
              setAdminError(null)
              setAdminMembers(null)
              setAdminOpen(true)
            },
          },
        ]}
      />

      {loading ? (
        <SettingsTableLoading rows={4} columns={4} />
      ) : loadError ? (
        <SettingsLoadError error={loadError} onRetry={() => { void loadLists() }} />
      ) : view ? (
        <DataTable
          rows={view.lists}
          columns={columns}
          getRowId={row => row.id}
          getRowLabel={row => row.address}
          searchable
          searchMatcher={(row, q) => row.name.toLowerCase().includes(q) || row.address.toLowerCase().includes(q)}
          emptyTitle={bi(locale, 'No visible mailing lists', 'لا توجد قوائم بريدية متاحة')}
          emptyDescription={bi(
            locale,
            'Open mailing lists on your domain or lists you are subscribed to will appear here.',
            'ستظهر هنا القوائم البريدية المفتوحة على نطاقك أو القوائم التي اشتركت فيها.',
          )}
        />
      ) : null}

      <Dialog
        open={adminOpen}
        onOpenChange={(open) => {
          if (!adminBusy) setAdminOpen(open)
        }}
        title={bi(locale, 'Mailing list administration', 'إدارة القائمة البريدية')}
        description={bi(
          locale,
          'Sign in with the list administrator password to view or update members.',
          'سجّل الدخول بكلمة مرور مسؤول القائمة لعرض الأعضاء أو تحديثهم.',
        )}
        footer={
          <Button variant="secondary" onClick={() => setAdminOpen(false)} disabled={adminBusy}>
            {t('common.close')}
          </Button>
        }
      >
        <div className="space-y-4">
          {adminError && <ErrorState message={adminError.message} unknownOutcome={adminError.unknownOutcome} />}

          <form className="ds-form" onSubmit={(e) => { void handleAdminSubmit(e) }} noValidate>
            <Field label={bi(locale, 'List address', 'عنوان القائمة')} required>
              {({ id }) => (
                <Input
                  id={id}
                  type="email"
                  value={adminListAddr}
                  onChange={e => {
                    setAdminListAddr(e.target.value)
                    setAdminMembers(null)
                  }}
                  placeholder="news@example.com"
                  technicalLtr
                  disabled={adminBusy}
                />
              )}
            </Field>
            <Field label={bi(locale, 'List password', 'كلمة مرور القائمة')} required>
              {({ id }) => (
                <Input
                  id={id}
                  type="password"
                  value={adminPassword}
                  onChange={e => setAdminPassword(e.target.value)}
                  allowPasswordToggle
                  disabled={adminBusy}
                />
              )}
            </Field>
            <div className="flex justify-end">
              <Button type="submit" variant="primary" loading={adminBusy} disabled={adminBusy}>
                {bi(locale, 'Load members', 'تحميل الأعضاء')}
              </Button>
            </div>
          </form>

          {adminMembers !== null && (
            <div className="pt-4 border-t border-line space-y-3">
              <div className="flex items-end gap-2">
                <div className="flex-1">
                  <Field label={bi(locale, 'Add member email', 'إضافة بريد عضو')}>
                    {({ id }) => (
                      <Input
                        id={id}
                        type="email"
                        value={newMember}
                        onChange={e => setNewMember(e.target.value)}
                        placeholder="member@example.com"
                        technicalLtr
                        disabled={adminBusy}
                      />
                    )}
                  </Field>
                </div>
                <Button
                  variant="secondary"
                  leadingIcon={<UserPlus className="size-4" />}
                  disabled={adminBusy || !newMember.trim()}
                  onClick={() => {
                    void callListAdmin('add', newMember.trim().toLowerCase())
                  }}
                >
                  {t('common.add')}
                </Button>
              </div>

              {adminMembers.length === 0 ? (
                <p className="m-0 text-[13px] leading-[20px] text-muted">
                  {bi(locale, 'This list currently has no members.', 'لا يوجد أعضاء في هذه القائمة حاليًا.')}
                </p>
              ) : (
                <ul className="m-0 p-0 list-none divide-y divide-line max-h-56 overflow-y-auto">
                  {adminMembers.map(member => (
                    <li key={member} className="flex items-center justify-between gap-2 py-2">
                      <Bdi className="font-mono text-[13px] leading-[20px] text-text">{member}</Bdi>
                      <Button
                        variant="ghost"
                        size="sm"
                        iconOnly
                        disabled={adminBusy}
                        aria-label={`${t('common.delete')} ${member}`}
                        onClick={() => {
                          void callListAdmin('remove', member)
                        }}
                      >
                        <Trash2 className="size-4 text-bad" aria-hidden="true" />
                      </Button>
                    </li>
                  ))}
                </ul>
              )}
            </div>
          )}

          {adminError?.unknownOutcome && (
            <div className="flex items-center gap-2 text-[12px] text-warn">
              <ShieldAlert className="size-4 shrink-0" aria-hidden="true" />
              <span>{t('states.unknownOutcomeBody')}</span>
            </div>
          )}
        </div>
      </Dialog>
    </div>
  )
}
