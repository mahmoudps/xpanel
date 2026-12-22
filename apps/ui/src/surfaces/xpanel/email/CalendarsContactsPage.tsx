import { CalendarPlus, Download, ExternalLink, Pencil, Plus, RefreshCw, Trash2 } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Button } from '../../../components/Button.tsx'
import { Form } from '../../../components/Form.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveFormNotice } from '../../../components/LiveFormNotice.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiDelete, apiGet, apiPatch, apiPost, apiPut } from '../../../lib/api-client.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import {
  CopyButton,
  EmailPageShell,
  getErrorDetail,
  launchXmailHandoff,
  LtrCode,
} from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'
import './messages.ts'

interface DavPrincipal {
  readonly kind: 'main' | 'mailbox'
  readonly login: string
  readonly server: string | null
  readonly principal: string | null
  readonly calendar: string | null
  readonly addressBook: string | null
  readonly profile: string | null
}

interface DavConfigView {
  readonly port: number
  readonly unsecuredDomains: readonly string[]
  readonly principals: readonly DavPrincipal[]
}

interface CalendarShare {
  readonly mailbox: string
  readonly permission: 'read' | 'read-write'
}

interface CollaborationCalendar {
  readonly id: string
  readonly name: string
  readonly color: string
  readonly timezone: string
  readonly eventCount: number
  readonly shares: readonly CalendarShare[]
}

interface CollaborationMailbox {
  readonly mailbox: string
  readonly revision: string
  readonly calendars: readonly CollaborationCalendar[]
  readonly contacts: { readonly count: number; readonly groupCount: number }
  readonly canCreateCalendar: boolean
  readonly refused?: string
}

interface CollaborationView {
  readonly mailboxes: readonly CollaborationMailbox[]
}

interface CollectionItem {
  readonly id: string | null
  readonly name: string
  readonly description: string
  readonly isDefault: boolean
  readonly removable?: boolean
}

interface CollectionsMailbox {
  readonly mailbox: string
  readonly revision: string
  readonly defaultCalendar: string | null
  readonly calendars: readonly { readonly id: string; readonly name: string; readonly description: string }[]
  readonly addressBooks: readonly CollectionItem[]
  readonly taskLists: readonly CollectionItem[]
  readonly refused?: string
}

interface CollectionsView {
  readonly mailboxes: readonly CollectionsMailbox[]
}

interface CalendarFlatRow {
  readonly id: string
  readonly mailbox: string
  readonly mailboxRevision: string
  readonly name: string
  readonly color: string
  readonly timezone: string
  readonly eventCount: number
  readonly shares: readonly CalendarShare[]
}

const CALENDAR_COLORS = [
  { value: 'oklch(0.45 0.1 175)', label: 'xpanelEmail.calendarsContacts.calendarColors.jade' },
  { value: 'oklch(0.48 0.15 250)', label: 'xpanelEmail.calendarsContacts.calendarColors.cobalt' },
  { value: 'oklch(0.55 0.14 65)', label: 'xpanelEmail.calendarsContacts.calendarColors.amber' },
  { value: 'oklch(0.50 0.16 20)', label: 'xpanelEmail.calendarsContacts.calendarColors.crimson' },
] as const

interface CollectionFormValues {
  readonly mailbox: string
  readonly revision: string
  readonly defaultCalendar: string
  readonly addressBooks: CollectionItem[]
  readonly taskLists: CollectionItem[]
  readonly descriptions: Record<string, string>
}

/** The collections form for the chosen mailbox, or the first usable one. */
function collectionFormValues(view: CollectionsView, targetMb: string): CollectionFormValues | null {
  const valid = view.mailboxes.filter(m => !m.refused)
  const chosen = valid.find(m => m.mailbox === targetMb) ?? valid[0]
  if (!chosen) return null
  const descriptions: Record<string, string> = {}
  for (const cal of chosen.calendars) descriptions[cal.id] = cal.description
  return {
    mailbox: chosen.mailbox,
    revision: chosen.revision,
    defaultCalendar: chosen.defaultCalendar ?? '',
    addressBooks: chosen.addressBooks.map(item => ({ ...item })),
    taskLists: chosen.taskLists.map(item => ({ ...item })),
    descriptions,
  }
}

export function CalendarsContactsPage(props: WorkspacePageProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()

  const [activeTab, setActiveTab] = useState('endpoints')
  const { data, loading, error: loadError, reload: loadAll } = useLiveResource(async (signal) => {
    const [davRes, collabRes, colRes] = await Promise.allSettled([
      apiGet<DavConfigView>('/api/account/calendars-contacts/connection', { signal }),
      apiGet<CollaborationView>('/api/account/collaboration', { signal }),
      apiGet<CollectionsView>('/api/account/mailx/collections', { signal }),
    ])
    if (davRes.status === 'rejected' && collabRes.status === 'rejected' && colRes.status === 'rejected') {
      throw davRes.reason
    }
    const value = <T,>(read: PromiseSettledResult<T>) => (read.status === 'fulfilled' ? read.value : null)
    const failure = (read: PromiseSettledResult<unknown>) => (read.status === 'rejected' ? (read.reason as unknown) : null)
    return {
      davConfig: value(davRes),
      collab: value(collabRes),
      collections: value(colRes),
      failures: { endpoints: failure(davRes), calendars: failure(collabRes), collections: failure(colRes) },
    }
  }, { topics: ['state', 'job'] })
  const error = useMemo(
    () => (loadError ? getErrorDetail(loadError, t('states.errorDefaultBody')) : null),
    [loadError, t],
  )
  const partFailure = (reason: unknown) => {
    if (!reason) return null
    const detail = getErrorDetail(reason, t('states.errorDefaultBody'))
    return (
      <ErrorState
        tone="warn"
        title={t('states.partialDataTitle')}
        message={detail.message}
        unknownOutcome={detail.unknownOutcome}
        onRetry={loadAll}
      />
    )
  }
  const davConfig = data?.davConfig ?? null
  const collab = data?.collab ?? null
  const collections = data?.collections ?? null

  // Calendar Create/Edit drawer
  const [calDrawerOpen, setCalDrawerOpen] = useState(false)
  const [editingCal, setEditingCal] = useState<CalendarFlatRow | null>(null)
  const [calMailbox, setCalMailbox] = useState('')
  const [calName, setCalName] = useState('')
  const [calColor, setCalColor] = useState<string>(CALENDAR_COLORS[0].value)
  const [calTimezone, setCalTimezone] = useState('UTC')
  const [calPending, setCalPending] = useState(false)
  const [calError, setCalError] = useState<string | null>(null)
  // Mailbox revisions as they were when the drawer opened; a concurrent change then gets a 409.
  const [calRevisions, setCalRevisions] = useState<Readonly<Record<string, string>>>({})

  // Delete calendar
  const [deleteCal, setDeleteCal] = useState<CalendarFlatRow | null>(null)

  // Collections tab state
  const [colMailboxChoice, setColMailboxChoice] = useState('')
  const savedCollection = useMemo(
    () => (collections ? collectionFormValues(collections, colMailboxChoice) : null),
    [collections, colMailboxChoice],
  )
  const colForm = useLiveForm<CollectionFormValues>(savedCollection, {
    mailbox: '',
    revision: '',
    defaultCalendar: '',
    addressBooks: [],
    taskLists: [],
    descriptions: {},
  })
  const {
    mailbox: colMailbox,
    defaultCalendar: colDefaultCal,
    addressBooks: colAddressBooks,
    taskLists: colTaskLists,
    descriptions: colDescriptions,
  } = colForm.values
  const setColDefaultCal = (value: string) => colForm.set('defaultCalendar', value)
  const setColAddressBooks = (update: (prev: CollectionItem[]) => CollectionItem[]) =>
    colForm.setValues(current => ({ ...current, addressBooks: update(current.addressBooks) }))
  const setColTaskLists = (update: (prev: CollectionItem[]) => CollectionItem[]) =>
    colForm.setValues(current => ({ ...current, taskLists: update(current.taskLists) }))
  const [newBookName, setNewBookName] = useState('')
  const [newTaskName, setNewTaskName] = useState('')
  const [colSaving, setColSaving] = useState(false)

  const selectColMailbox = (nextMb: string) => {
    if (!collections) return
    const next = collectionFormValues(collections, nextMb)
    if (!next) return
    setColMailboxChoice(next.mailbox)
    colForm.setValues(next)
  }

  const calendarRows = useMemo<CalendarFlatRow[]>(() => {
    if (!collab) return []
    const rows: CalendarFlatRow[] = []
    for (const mb of collab.mailboxes) {
      if (mb.refused) continue
      for (const cal of mb.calendars) {
        rows.push({
          id: cal.id,
          mailbox: mb.mailbox,
          mailboxRevision: mb.revision,
          name: cal.name,
          color: cal.color,
          timezone: cal.timezone,
          eventCount: cal.eventCount,
          shares: cal.shares,
        })
      }
    }
    return rows
  }, [collab])

  const validMailboxes = useMemo(
    () => (collab?.mailboxes.filter(m => !m.refused).map(m => m.mailbox) ?? []),
    [collab],
  )

  const snapshotCalRevisions = () => {
    setCalRevisions(Object.fromEntries((collab?.mailboxes ?? []).map(m => [m.mailbox, m.revision])))
  }

  const openCreateCalendar = () => {
    snapshotCalRevisions()
    setEditingCal(null)
    setCalMailbox(validMailboxes[0] ?? '')
    setCalName('')
    setCalColor(CALENDAR_COLORS[0].value)
    setCalTimezone('UTC')
    setCalError(null)
    setCalDrawerOpen(true)
  }

  const openEditCalendar = (row: CalendarFlatRow) => {
    snapshotCalRevisions()
    setEditingCal(row)
    setCalMailbox(row.mailbox)
    setCalName(row.name)
    setCalColor(row.color)
    setCalTimezone(row.timezone)
    setCalError(null)
    setCalDrawerOpen(true)
  }

  const handleSaveCalendar = async (e: React.FormEvent) => {
    e.preventDefault()
    if (!collab || calPending) return
    const mb = collab.mailboxes.find(m => m.mailbox === calMailbox)
    const openedRevision = editingCal ? editingCal.mailboxRevision : calRevisions[calMailbox]
    if (!mb || !openedRevision) {
      setCalError(t('xpanelEmail.calendarsContacts.selectValidMailbox'))
      return
    }
    setCalPending(true)
    setCalError(null)
    try {
      if (editingCal) {
        await apiPatch(`/api/account/collaboration/calendars/${encodeURIComponent(editingCal.id)}`, {
          mailbox: editingCal.mailbox,
          name: calName.trim(),
          color: calColor.trim(),
          timezone: calTimezone.trim(),
          expectedRevision: openedRevision,
        })
        pushToast({ title: t('xpanelEmail.calendarsContacts.calendarUpdated'), description: calName.trim(), tone: 'ok' })
      } else {
        await apiPost('/api/account/collaboration/calendars', {
          mailbox: calMailbox,
          name: calName.trim(),
          color: calColor.trim(),
          timezone: calTimezone.trim(),
          expectedRevision: openedRevision,
        })
        pushToast({ title: t('xpanelEmail.calendarsContacts.calendarCreated'), description: calName.trim(), tone: 'ok' })
      }
      setCalDrawerOpen(false)
      await loadAll()
    } catch (err) {
      setCalError(getErrorDetail(err, t('states.errorDefaultBody')).message)
    } finally {
      setCalPending(false)
    }
  }

  const handleSaveCollections = async () => {
    if (!collections || !colMailbox || colSaving) return
    setColSaving(true)
    try {
      const updated = await apiPut<CollectionsView>('/api/account/mailx/collections', {
        mailbox: colMailbox,
        expectedRevision: colForm.values.revision,
        defaultCalendar: colDefaultCal || null,
        descriptions: colDescriptions,
        addressBooks: colAddressBooks.map(({ id, name, description, isDefault }) => ({
          id,
          name,
          description,
          isDefault,
        })),
        taskLists: colTaskLists.map(({ id, name, description, isDefault }) => ({
          id,
          name,
          description,
          isDefault,
        })),
      })
      colForm.markSaved()
      const stored = collectionFormValues(updated, colMailbox)
      if (stored) colForm.setValues(stored)
      await loadAll()
      pushToast({ title: t('xpanelEmail.calendarsContacts.collectionSettingsSaved'), tone: 'ok' })
    } catch (err) {
      pushToast({
        title: t('xpanelEmail.calendarsContacts.couldNotSaveCollections'),
        description: getErrorDetail(err, t('states.errorDefaultBody')).message,
        tone: 'bad',
      })
    } finally {
      setColSaving(false)
    }
  }

  const handleOpenXmail = async (mailbox: string, landing: 'calendar' | 'contacts') => {
    const res = await launchXmailHandoff(mailbox, landing)
    if (!res.ok) {
      pushToast({
        title: t('xpanelEmail.calendarsContacts.couldNotOpenXmail'),
        description: res.message ?? t('states.errorDefaultBody'),
        tone: 'bad',
      })
    }
  }

  const davColumns = useMemo<DataTableColumn<DavPrincipal>[]>(() => [
    {
      id: 'login',
      header: t('xpanelEmail.calendarsContacts.accountMailbox'),
      sortValue: row => row.login,
      mobileRole: 'primary',
      cell: row => (
        <div className="space-y-1">
          <div className="font-medium text-text"><LtrCode>{row.login}</LtrCode></div>
          <StatusBadge
            tone={row.kind === 'main' ? 'info' : 'neutral'}
            label={row.kind === 'main' ? t('xpanelEmail.calendarsContacts.accountOwner') : t('xpanelEmail.calendarsContacts.mailbox')}
          />
        </div>
      ),
    },
    {
      id: 'endpoints',
      header: t('xpanelEmail.calendarsContacts.caldavCarddavUris'),
      mobileRole: 'secondary',
      cell: row =>
        row.principal ? (
          <div className="space-y-1.5 text-[12px]">
            <div className="flex items-center gap-1.5">
              <span className="text-muted shrink-0">{t('xpanelEmail.calendarsContacts.principal')}</span>
              <LtrCode className="break-all">{row.principal}</LtrCode>
              <CopyButton value={row.principal} />
            </div>
            {row.calendar && (
              <div className="flex items-center gap-1.5">
                <span className="text-muted shrink-0">CalDAV:</span>
                <LtrCode className="break-all">{row.calendar}</LtrCode>
                <CopyButton value={row.calendar} />
              </div>
            )}
            {row.addressBook && (
              <div className="flex items-center gap-1.5">
                <span className="text-muted shrink-0">CardDAV:</span>
                <LtrCode className="break-all">{row.addressBook}</LtrCode>
                <CopyButton value={row.addressBook} />
              </div>
            )}
          </div>
        ) : (
          <span className="text-[13px] text-warn">
            {t('xpanelEmail.calendarsContacts.requiresDomainActiveTlsCertificate')}
          </span>
        ),
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row =>
        row.profile ? (
          <a
            href={row.profile}
            download="calendars-contacts.mobileconfig"
            className="ds-btn ds-btn--secondary ds-btn--sm"
          >
            <Download className="size-3.5" aria-hidden="true" />
            <span>{t('xpanelEmail.calendarsContacts.appleProfile')}</span>
          </a>
        ) : (
          <span className="text-[12px] text-muted">—</span>
        ),
    },
  ], [t])

  const calColumns = useMemo<DataTableColumn<CalendarFlatRow>[]>(() => [
    {
      id: 'name',
      header: t('xpanelEmail.calendarsContacts.calendar'),
      sortValue: row => row.name,
      mobileRole: 'primary',
      cell: row => (
        <div className="space-y-0.5">
          <div className="font-medium text-text">{row.name}</div>
          <div className="text-[12px] text-muted"><LtrCode>{row.mailbox}</LtrCode></div>
        </div>
      ),
    },
    {
      id: 'events',
      header: t('xpanelEmail.calendarsContacts.events'),
      numeric: true,
      sortValue: row => row.eventCount,
      mobileRole: 'metric',
      cell: row => <span className="tabular-nums">{formatNumber(row.eventCount, locale)}</span>,
    },
    {
      id: 'shares',
      header: t('xpanelEmail.calendarsContacts.delegationShares'),
      mobileRole: 'secondary',
      cell: row =>
        row.shares.length === 0 ? (
          <span className="text-[13px] text-muted">{t('xpanelEmail.calendarsContacts.private')}</span>
        ) : (
          <div className="flex flex-wrap gap-1.5">
            {row.shares.map(s => (
              <StatusBadge
                key={s.mailbox}
                tone={s.permission === 'read-write' ? 'info' : 'neutral'}
                label={`${s.mailbox} (${s.permission})`}
              />
            ))}
          </div>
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
            leadingIcon={<ExternalLink className="size-3.5" />}
            onClick={() => { void handleOpenXmail(row.mailbox, 'calendar') }}
          >
            {t('xpanelEmail.calendarsContacts.openXmail')}
          </Button>
          <Button
            variant="secondary"
            size="sm"
            leadingIcon={<Pencil className="size-3.5" />}
            onClick={() => openEditCalendar(row)}
          >
            {t('common.edit')}
          </Button>
          <Button
            variant="ghost"
            size="sm"
            iconOnly
            aria-label={t('common.delete')}
            onClick={() => setDeleteCal(row)}
          >
            <Trash2 className="size-4 text-bad" />
          </Button>
        </div>
      ),
    },
  ], [locale, t])

  const currentColMailbox = collections?.mailboxes.find(m => m.mailbox === colMailbox)

  return (
    <EmailPageShell
      {...props}
      primaryAction={{
        label: t('xpanelEmail.calendarsContacts.createCalendar'),
        icon: <CalendarPlus className="size-4" />,
        disabled: validMailboxes.length === 0,
        onClick: openCreateCalendar,
      }}
      secondaryActions={[
        {
          id: 'refresh',
          label: t('common.refresh'),
          icon: <RefreshCw className="size-4" />,
          onSelect: () => {
            void loadAll()
          },
        },
      ]}
    >
      {loading ? (
        <TableSkeleton rows={5} columns={4} />
      ) : error ? (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={loadAll}
        />
      ) : (
        <Tabs
          value={activeTab}
          onValueChange={setActiveTab}
          items={[
            {
              value: 'endpoints',
              label: t('xpanelEmail.calendarsContacts.caldavCarddavSync'),
              content: partFailure(data?.failures.endpoints) ?? (
                <div className="space-y-4">
                  <DataTable
                    rows={[...(davConfig?.principals ?? [])]}
                    columns={davColumns}
                    getRowId={r => `${r.kind}:${r.login}`}
                    getRowLabel={r => r.login}
                    searchable
                    searchPlaceholder={t('xpanelEmail.calendarsContacts.searchAccounts')}
                    searchMatcher={(r, q) => r.login.toLowerCase().includes(q)}
                    emptyTitle={t('xpanelEmail.calendarsContacts.noDavEndpointsAvailable')}
                  />
                  {davConfig && davConfig.unsecuredDomains.length > 0 && (
                    <Card className="space-y-2">
                      <CardHeader
                        title={t('xpanelEmail.calendarsContacts.domainsWithoutTlsCoverage')}
                        subtitle={t('xpanelEmail.calendarsContacts.caldavCarddavRequiresHttpsInstall')}
                      />
                      <CardBody>
                        <div className="flex flex-wrap gap-2">
                          {davConfig.unsecuredDomains.map(d => (
                            <StatusBadge key={d} tone="warn" label={d} />
                          ))}
                        </div>
                      </CardBody>
                    </Card>
                  )}
                </div>
              ),
            },
            {
              value: 'calendars',
              label: t('xpanelEmail.calendarsContacts.calendarsDelegation'),
              content: partFailure(data?.failures.calendars) ?? (
                <DataTable
                  rows={calendarRows}
                  columns={calColumns}
                  getRowId={r => `${r.mailbox}:${r.id}`}
                  getRowLabel={r => r.name}
                  searchable
                  searchPlaceholder={t('xpanelEmail.calendarsContacts.searchCalendars')}
                  searchMatcher={(r, q) =>
                    r.name.toLowerCase().includes(q) || r.mailbox.toLowerCase().includes(q)
                  }
                  emptyTitle={t('xpanelEmail.calendarsContacts.noCalendarsYet')}
                  emptyDescription={t('xpanelEmail.calendarsContacts.createCalendarOneMailboxesSync')}
                />
              ),
            },
            {
              value: 'collections',
              label: t('xpanelEmail.calendarsContacts.addressBooksTaskLists'),
              content: partFailure(data?.failures.collections) ?? (
                <div className="space-y-6">
                  <Card className="space-y-4">
                    <LiveFormNotice form={colForm} />
                    <div className="flex flex-wrap items-end justify-between gap-4">
                      <div className="flex flex-wrap items-end gap-4">
                        <Field label={t('xpanelEmail.common.mailbox')} className="min-w-[220px]">
                          {({ id }) => (
                            <Select
                              id={id}
                              value={colMailbox}
                              onValueChange={selectColMailbox}
                              options={(collections?.mailboxes.filter(m => !m.refused) ?? []).map(m => ({
                                value: m.mailbox,
                                label: m.mailbox,
                              }))}
                            />
                          )}
                        </Field>
                        {currentColMailbox && currentColMailbox.calendars.length > 0 && (
                          <Field label={t('xpanelEmail.calendarsContacts.defaultCalendar')} className="min-w-[200px]">
                            {({ id }) => (
                              <Select
                                id={id}
                                value={colDefaultCal}
                                onValueChange={setColDefaultCal}
                                options={currentColMailbox.calendars.map(c => ({ value: c.id, label: c.name }))}
                              />
                            )}
                          </Field>
                        )}
                      </div>
                      <div className="flex flex-wrap items-center gap-2">
                        {colMailbox && (
                          <Button
                            variant="secondary"
                            size="sm"
                            leadingIcon={<ExternalLink className="size-3.5" />}
                            onClick={() => { void handleOpenXmail(colMailbox, 'contacts') }}
                          >
                            {t('xpanelEmail.calendarsContacts.openXmailContacts')}
                          </Button>
                        )}
                        <Button
                          variant="primary"
                          size="sm"
                          loading={colSaving}
                          disabled={!colMailbox}
                          onClick={() => { void handleSaveCollections() }}
                        >
                          {t('common.save')}
                        </Button>
                      </div>
                    </div>

                    {/* Address Books */}
                    <div className="space-y-3 pt-4 border-t border-line">
                      <h3 className="text-[16px] font-semibold text-text">
                        {t('xpanelEmail.calendarsContacts.addressBooksCarddav')}
                      </h3>
                      <div className="space-y-2">
                        {colAddressBooks.map((book, idx) => (
                          <div key={book.id ?? `new-ab-${idx}`} className="flex flex-wrap items-center justify-between gap-2 rounded-control border border-line bg-subtle px-3 py-2">
                            <div className="flex items-center gap-2 min-w-0">
                              <span className="font-medium text-text">{book.name}</span>
                              {book.isDefault && <StatusBadge tone="ok" label={t('xpanelEmail.calendarsContacts.default')} />}
                            </div>
                            <div className="flex items-center gap-2">
                              {!book.isDefault && (
                                <Button
                                  variant="ghost"
                                  size="sm"
                                  onClick={() =>
                                    setColAddressBooks(prev =>
                                      prev.map((item, i) => ({ ...item, isDefault: i === idx })),
                                    )
                                  }
                                >
                                  {t('xpanelEmail.calendarsContacts.setDefault')}
                                </Button>
                              )}
                              {book.removable !== false && (
                                <Button
                                  variant="ghost"
                                  size="sm"
                                  iconOnly
                                  aria-label={t('common.delete')}
                                  onClick={() =>
                                    setColAddressBooks(prev => prev.filter((_, i) => i !== idx))
                                  }
                                >
                                  <Trash2 className="size-4 text-bad" />
                                </Button>
                              )}
                            </div>
                          </div>
                        ))}
                      </div>
                      <div className="flex flex-wrap items-center gap-2">
                        <Input
                          aria-label={t('xpanelEmail.calendarsContacts.newAddressBookName')}
                          value={newBookName}
                          onChange={e => setNewBookName(e.target.value)}
                          placeholder={t('xpanelEmail.calendarsContacts.addAddressBook')}
                          className="max-w-xs"
                        />
                        <Button
                          variant="secondary"
                          size="sm"
                          leadingIcon={<Plus className="size-3.5" />}
                          disabled={!newBookName.trim()}
                          onClick={() => {
                            setColAddressBooks(prev => [
                              ...prev,
                              { id: null, name: newBookName.trim(), description: '', isDefault: prev.length === 0, removable: true },
                            ])
                            setNewBookName('')
                          }}
                        >
                          {t('common.add')}
                        </Button>
                      </div>
                    </div>

                    {/* Task Lists */}
                    <div className="space-y-3 pt-4 border-t border-line">
                      <h3 className="text-[16px] font-semibold text-text">
                        {t('xpanelEmail.calendarsContacts.taskLists')}
                      </h3>
                      <div className="space-y-2">
                        {colTaskLists.map((list, idx) => (
                          <div key={list.id ?? `new-tl-${idx}`} className="flex flex-wrap items-center justify-between gap-2 rounded-control border border-line bg-subtle px-3 py-2">
                            <div className="flex items-center gap-2 min-w-0">
                              <span className="font-medium text-text">{list.name}</span>
                              {list.isDefault && <StatusBadge tone="ok" label={t('xpanelEmail.calendarsContacts.default')} />}
                            </div>
                            <div className="flex items-center gap-2">
                              {!list.isDefault && (
                                <Button
                                  variant="ghost"
                                  size="sm"
                                  onClick={() =>
                                    setColTaskLists(prev =>
                                      prev.map((item, i) => ({ ...item, isDefault: i === idx })),
                                    )
                                  }
                                >
                                  {t('xpanelEmail.calendarsContacts.setDefault')}
                                </Button>
                              )}
                              {list.removable !== false && (
                                <Button
                                  variant="ghost"
                                  size="sm"
                                  iconOnly
                                  aria-label={t('common.delete')}
                                  onClick={() =>
                                    setColTaskLists(prev => prev.filter((_, i) => i !== idx))
                                  }
                                >
                                  <Trash2 className="size-4 text-bad" />
                                </Button>
                              )}
                            </div>
                          </div>
                        ))}
                      </div>
                      <div className="flex flex-wrap items-center gap-2">
                        <Input
                          aria-label={t('xpanelEmail.calendarsContacts.newTaskListName')}
                          value={newTaskName}
                          onChange={e => setNewTaskName(e.target.value)}
                          placeholder={t('xpanelEmail.calendarsContacts.addTaskList')}
                          className="max-w-xs"
                        />
                        <Button
                          variant="secondary"
                          size="sm"
                          leadingIcon={<Plus className="size-3.5" />}
                          disabled={!newTaskName.trim()}
                          onClick={() => {
                            setColTaskLists(prev => [
                              ...prev,
                              { id: null, name: newTaskName.trim(), description: '', isDefault: prev.length === 0, removable: true },
                            ])
                            setNewTaskName('')
                          }}
                        >
                          {t('common.add')}
                        </Button>
                      </div>
                    </div>
                  </Card>
                </div>
              ),
            },
          ]}
        />
      )}

      {/* Create / Edit Calendar Drawer */}
      <Drawer
        open={calDrawerOpen}
        onOpenChange={setCalDrawerOpen}
        title={editingCal ? t('xpanelEmail.calendarsContacts.editCalendar') : t('xpanelEmail.calendarsContacts.createCalendar')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setCalDrawerOpen(false)} disabled={calPending}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" form="collab-cal-form" variant="primary" loading={calPending}>
              {t('common.save')}
            </Button>
          </>
        }
      >
        <Form id="collab-cal-form" className="ds-form" onSubmit={e => { void handleSaveCalendar(e) }}>
          <Field label={t('xpanelEmail.calendarsContacts.ownerMailbox')} required>
            {({ id }) => (
              <Select
                id={id}
                value={calMailbox}
                disabled={Boolean(editingCal)}
                onValueChange={setCalMailbox}
                options={validMailboxes.map(mb => ({ value: mb, label: mb }))}
              />
            )}
          </Field>

          <Field label={t('xpanelEmail.calendarsContacts.calendarName')} required>
            {({ id }) => (
              <Input
                id={id}
                value={calName}
                onChange={e => setCalName(e.target.value)}
                placeholder={t('xpanelEmail.calendarsContacts.teamSchedule')}
                required
              />
            )}
          </Field>

          <Field label={t('xpanelEmail.calendarsContacts.color')}>
            {({ id }) => (
              <Select
                id={id}
                value={calColor}
                onValueChange={setCalColor}
                options={CALENDAR_COLORS.map(c => ({
                  value: c.value,
                  label: t(c.label),
                }))}
              />
            )}
          </Field>

          <Field label={t('xpanelEmail.calendarsContacts.timeZoneIana')} required>
            {({ id }) => (
              <Input
                id={id}
                technicalLtr
                value={calTimezone}
                onChange={e => setCalTimezone(e.target.value)}
                placeholder="UTC"
                required
              />
            )}
          </Field>
          {calError && <ErrorState message={calError} />}
        </Form>
      </Drawer>

      {/* Delete Calendar Confirm */}
      <ConfirmDialog
        reversible={false}
        open={Boolean(deleteCal)}
        onOpenChange={(open) => {
          if (!open) setDeleteCal(null)
        }}
        title={t('xpanelEmail.calendarsContacts.deleteCalendar')}
        description={t('xpanelEmail.calendarsContacts.calendarEventsDeletedServerEvery')}
        targetLabel={deleteCal?.name ?? ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!deleteCal) return
          await apiDelete(`/api/account/collaboration/calendars/${encodeURIComponent(deleteCal.id)}`, {
            mailbox: deleteCal.mailbox,
            expectedRevision: deleteCal.mailboxRevision,
          })
          pushToast({ title: t('xpanelEmail.calendarsContacts.calendarDeleted'), description: deleteCal.name, tone: 'ok' })
          await loadAll()
        }}
      />
    </EmailPageShell>
  )
}
