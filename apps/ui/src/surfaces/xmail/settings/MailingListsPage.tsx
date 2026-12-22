import { KeyRound, ShieldAlert, Trash2, UserPlus } from 'lucide-react'
import { useCallback, useMemo, useState, type FormEvent } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Form } from '../../../components/Form.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import {
  formatApiError,
  SettingsLoadError,
  SettingsTableLoading,
  useXmailPageMeta,
  type WorkspacePageProps,
} from './shared.tsx'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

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

  const { data: view, loading, error, reload: loadLists } = useLiveResource((signal) =>
    apiGet<MailboxMailingListsView>('/api/webmail/mailing-lists', { signal }),
  )
  const loadError = error ? formatApiError(error, locale) : null
  const [togglingId, setTogglingId] = useState<string | null>(null)

  // List Admin dialog (using list password)
  const [adminOpen, setAdminOpen] = useState(false)
  const [adminListAddr, setAdminListAddr] = useState('')
  const [adminPassword, setAdminPassword] = useState('')
  const [adminMembers, setAdminMembers] = useState<readonly string[] | null>(null)
  const [newMember, setNewMember] = useState('')
  const [adminBusy, setAdminBusy] = useState(false)
  const [adminError, setAdminError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)

  const handleToggleSubscription = useCallback(async (row: MailboxMailingListRow, subscribed: boolean) => {
    if (togglingId) return
    setTogglingId(row.id)
    try {
      await apiPut<MailboxMailingListsView>(
        `/api/webmail/mailing-lists/${encodeURIComponent(row.id)}/subscription`,
        { subscribed, expectedRevision: row.revision },
      )
      await loadLists()
      pushToast({
        title: subscribed
          ? translate(locale, 'xmailSettings.mailingLists.subscribedMailingList')
          : translate(locale, 'xmailSettings.mailingLists.unsubscribedMailingList'),
        tone: 'ok',
      })
    } catch (err) {
      pushToast({ title: formatApiError(err, locale).message, tone: 'bad' })
    } finally {
      setTogglingId(null)
    }
  }, [togglingId, locale, pushToast, loadLists])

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
        pushToast({ title: translate(locale, 'xmailSettings.mailingLists.memberAdded'), tone: 'ok' })
      } else if (op === 'remove') {
        pushToast({ title: translate(locale, 'xmailSettings.mailingLists.memberRemoved'), tone: 'ok' })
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
        message: translate(locale, 'xmailSettings.mailingLists.listAddressAdministratorPasswordRequired'),
        unknownOutcome: false,
      })
      return
    }
    await callListAdmin('read', null)
  }

  const columns = useMemo<DataTableColumn<MailboxMailingListRow>[]>(() => [
    {
      id: 'name',
      header: translate(locale, 'xmailSettings.mailingLists.mailingList'),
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
      header: translate(locale, 'xmailSettings.mailingLists.policies'),
      mobileRole: 'secondary',
      cell: row => (
        <div className="flex flex-wrap items-center gap-2 text-[12px] leading-[18px] text-text-2">
          <span>
            {row.subscriptionPolicy === 'open'
              ? translate(locale, 'xmailSettings.mailingLists.openJoin')
              : translate(locale, 'xmailSettings.mailingLists.closedJoin')}
          </span>
          <span>·</span>
          <span>
            {row.postingPolicy === 'open'
              ? translate(locale, 'xmailSettings.mailingLists.openPosting')
              : row.postingPolicy === 'members'
                ? translate(locale, 'xmailSettings.mailingLists.membersOnly')
                : translate(locale, 'xmailSettings.mailingLists.moderated')}
          </span>
        </div>
      ),
    },
    {
      id: 'membership',
      header: translate(locale, 'xmailSettings.mailingLists.membership'),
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
              ? translate(locale, 'xmailSettings.mailingLists.subscribed')
              : row.membership === 'review_required'
                ? translate(locale, 'xmailSettings.common.reviewRequired')
                : translate(locale, 'xmailSettings.mailingLists.notSubscribed')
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
              {translate(locale, 'xmailSettings.mailingLists.unsubscribe')}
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
              {translate(locale, 'xmailSettings.mailingLists.subscribe')}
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
              label={translate(locale, 'xmailSettings.mailingLists.configurationOnly')}
            />
          ) : undefined
        }
        secondaryActions={[
          {
            id: 'list-admin',
            label: translate(locale, 'xmailSettings.mailingLists.manageListPassword'),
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
          emptyTitle={translate(locale, 'xmailSettings.mailingLists.noVisibleMailingLists')}
          emptyDescription={translate(locale, 'xmailSettings.mailingLists.openMailingListsDomainLists')}
        />
      ) : null}

      <Dialog
        open={adminOpen}
        onOpenChange={(open) => {
          if (!adminBusy) setAdminOpen(open)
        }}
        title={translate(locale, 'xmailSettings.mailingLists.mailingListAdministration')}
        description={translate(locale, 'xmailSettings.mailingLists.signListAdministratorPasswordView')}
        footer={
          <Button variant="secondary" onClick={() => setAdminOpen(false)} disabled={adminBusy}>
            {t('common.close')}
          </Button>
        }
      >
        <div className="space-y-4">
          {adminError && <ErrorState message={adminError.message} unknownOutcome={adminError.unknownOutcome} />}

          <Form className="ds-form" onSubmit={(e) => { void handleAdminSubmit(e) }}>
            <Field label={translate(locale, 'xmailSettings.mailingLists.listAddress')} required>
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
            <Field label={translate(locale, 'xmailSettings.mailingLists.listPassword')} required>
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
                {translate(locale, 'xmailSettings.mailingLists.loadMembers')}
              </Button>
            </div>
          </Form>

          {adminMembers !== null && (
            <div className="pt-4 border-t border-line space-y-3">
              <div className="flex items-end gap-2">
                <div className="flex-1">
                  <Field label={translate(locale, 'xmailSettings.mailingLists.addMemberEmail')}>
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
                <p className="text-[13px] leading-[20px] text-muted">
                  {translate(locale, 'xmailSettings.mailingLists.listCurrentlyHasNoMembers')}
                </p>
              ) : (
                <ul className="p-0 list-none divide-y divide-line max-h-56 overflow-y-auto">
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
