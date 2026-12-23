import {
  Check,
  Copy,
  Download,
  FolderPlus,
  Plus,
  RefreshCw,
  Share2,
  Trash2,
} from 'lucide-react'
import { useMemo, useState, type FormEvent } from 'react'
import { ActionMenu } from '../../../components/ActionMenu.tsx'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Form } from '../../../components/Form.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { Columns } from '../../../components/Columns.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { Skeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { ApiError } from '../../../lib/api-client.ts'
import { downloadTextFile } from '../../../lib/download.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import type { WorkspaceViewProps } from '../../WorkspaceView.tsx'
import {
  CALENDAR_COLOR_PRESETS,
  COMMON_TIMEZONES,
  createCalendar,
  createContactGroup,
  deleteCalendar,
  deleteContactGroup,
  exportCalendarIcs,
  fetchCalendarsWorkspace,
  fetchContactGroups,
  fetchWebmailDavConfig,
  resolveCalendarColorPreset,
  revokeCalendarShare,
  shareCalendar,
  updateCalendar,
  updateContactGroup,
  type PimCalendar,
  type PimCalendarWorkspace,
  type PimContactGroup,
  type PimContactGroupsSnapshot,
  type PimDavConfig,
} from './pim-api.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import './messages.ts'

const EMAIL_RE = /^[^\s@/\\]+@[^\s@/\\]+$/

const COLOR_LABEL_KEYS: Record<'jade' | 'blue' | 'green' | 'amber' | 'red' | 'slate', string> = {
  jade: 'xmailPim.settings.colorJade',
  blue: 'xmailPim.settings.colorBlue',
  green: 'xmailPim.settings.colorGreen',
  amber: 'xmailPim.settings.colorAmber',
  red: 'xmailPim.settings.colorRed',
  slate: 'xmailPim.settings.colorSlate',
}

export function CalendarContactSettingsPage({ surface, section, page }: WorkspaceViewProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const { pushToast } = useToast()

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)

  const [activeTab, setActiveTab] = useState('calendars')
  const { data, loading, error, stale, reload: loadAll } = useLiveResource(async () => {
    const [cals, groups, dav] = await Promise.allSettled([
      fetchCalendarsWorkspace(),
      fetchContactGroups(),
      fetchWebmailDavConfig(),
    ])
    if (cals.status === 'rejected') throw cals.reason
    return { calWorkspace: cals.value, groups, dav }
  })
  const calWorkspace: PimCalendarWorkspace | null = data?.calWorkspace ?? null
  const groupsSnapshot: PimContactGroupsSnapshot | null = data?.groups.status === 'fulfilled' ? data.groups.value : null
  const davConfig: PimDavConfig | null = data?.dav.status === 'fulfilled' ? data.dav.value : null
  const describeFailure = (err: unknown): { readonly message: string; readonly unknownOutcome: boolean; readonly hostGated: boolean } =>
    err instanceof ApiError
      ? {
          message: err.reason === 'dav_store_too_large' ? t('xmailPim.pim.tooLargeError') : err.message,
          unknownOutcome: err.unknownOutcome,
          hostGated: err.hostGated,
        }
      : { message: t('states.errorDefaultBody'), unknownOutcome: false, hostGated: false }
  const loadError = error ? describeFailure(error) : null
  const groupsError = data?.groups.status === 'rejected' ? describeFailure(data.groups.reason) : null
  const davError = data?.dav.status === 'rejected' ? describeFailure(data.dav.reason) : null

  // Create / Edit Calendar Drawer
  const [calDrawerOpen, setCalDrawerOpen] = useState(false)
  const [editingCalendar, setEditingCalendar] = useState<PimCalendar | null>(null)
  const [calName, setCalName] = useState('')
  const [calColor, setCalColor] = useState<string>(CALENDAR_COLOR_PRESETS[0]!.oklch)
  const [calTimezone, setCalTimezone] = useState('UTC')
  const [calSaving, setCalSaving] = useState(false)
  const [calFormError, setCalFormError] = useState<string | null>(null)

  // Share Calendar Drawer
  const [shareTarget, setShareTarget] = useState<PimCalendar | null>(null)
  const [shareRecipient, setShareRecipient] = useState('')
  const [sharePermission, setSharePermission] = useState<'read' | 'read-write'>('read')
  const [shareBusy, setShareBusy] = useState(false)
  const [shareError, setShareError] = useState<string | null>(null)

  // Delete Calendar Confirm
  const [deleteCalTarget, setDeleteCalTarget] = useState<PimCalendar | null>(null)

  // Create / Rename Group Dialog
  const [groupDialogOpen, setGroupDialogOpen] = useState(false)
  const [editingGroup, setEditingGroup] = useState<PimContactGroup | null>(null)
  const [groupNameInput, setGroupNameInput] = useState('')
  const [groupSaving, setGroupSaving] = useState(false)
  const [groupError, setGroupError] = useState<string | null>(null)

  // Delete Group Confirm
  const [deleteGroupTarget, setDeleteGroupTarget] = useState<PimContactGroup | null>(null)

  const openCreateCalendar = () => {
    setEditingCalendar(null)
    setCalName('')
    setCalColor(CALENDAR_COLOR_PRESETS[0]!.oklch)
    setCalTimezone('UTC')
    setCalFormError(null)
    setCalDrawerOpen(true)
  }

  const openEditCalendar = (cal: PimCalendar) => {
    setEditingCalendar(cal)
    setCalName(cal.name)
    setCalColor(resolveCalendarColorPreset(cal.color).oklch)
    setCalTimezone(cal.timezone || 'UTC')
    setCalFormError(null)
    setCalDrawerOpen(true)
  }

  const handleSaveCalendar = async (e?: FormEvent) => {
    e?.preventDefault()
    if (calSaving) return
    const cleanName = calName.trim()
    if (!cleanName) {
      setCalFormError(t('xmailPim.settings.calNameLabel'))
      return
    }
    setCalSaving(true)
    setCalFormError(null)
    try {
      if (editingCalendar) {
        await updateCalendar(editingCalendar.id, {
          name: cleanName,
          color: calColor,
          timezone: calTimezone,
          expectedRevision: editingCalendar.revision || undefined,
        })
        pushToast({ title: t('xmailPim.settings.calUpdated'), description: cleanName, tone: 'ok' })
      } else {
        await createCalendar({
          name: cleanName,
          color: calColor,
          timezone: calTimezone,
          expectedRevision: calWorkspace?.revision || undefined,
        })
        pushToast({ title: t('xmailPim.settings.calCreated'), description: cleanName, tone: 'ok' })
      }
      setCalDrawerOpen(false)
      await loadAll()
    } catch (err) {
      setCalFormError(err instanceof Error ? err.message : t('states.errorDefaultBody'))
    } finally {
      setCalSaving(false)
    }
  }

  const handleAddShare = async (e?: FormEvent) => {
    e?.preventDefault()
    if (!shareTarget || shareBusy) return
    const principal = shareRecipient.trim().toLowerCase()
    if (!EMAIL_RE.test(principal)) {
      setShareError(t('xmailPim.cal.errAttendeesInvalid'))
      return
    }
    setShareBusy(true)
    setShareError(null)
    try {
      const updated = await shareCalendar(shareTarget.id, {
        principal,
        permission: sharePermission,
        expectedRevision: shareTarget.revision || undefined,
      })
      setShareTarget(updated)
      setShareRecipient('')
      pushToast({ title: t('xmailPim.settings.calShareAdded'), description: principal, tone: 'ok' })
      await loadAll()
    } catch (err) {
      setShareError(err instanceof Error ? err.message : t('states.errorDefaultBody'))
    } finally {
      setShareBusy(false)
    }
  }

  const handleRevokeShare = async (principal: string) => {
    if (!shareTarget || shareBusy) return
    setShareBusy(true)
    setShareError(null)
    try {
      const updated = await revokeCalendarShare(shareTarget.id, {
        principal,
        expectedRevision: shareTarget.revision || undefined,
      })
      setShareTarget(updated)
      pushToast({ title: t('xmailPim.settings.calShareRevoked'), description: principal, tone: 'ok' })
      await loadAll()
    } catch (err) {
      setShareError(err instanceof Error ? err.message : t('states.errorDefaultBody'))
    } finally {
      setShareBusy(false)
    }
  }

  const openCreateGroup = () => {
    setEditingGroup(null)
    setGroupNameInput('')
    setGroupError(null)
    setGroupDialogOpen(true)
  }

  const openRenameGroup = (group: PimContactGroup) => {
    setEditingGroup(group)
    setGroupNameInput(group.name)
    setGroupError(null)
    setGroupDialogOpen(true)
  }

  const handleSaveGroup = async (e?: FormEvent) => {
    e?.preventDefault()
    if (groupSaving || !groupsSnapshot) return
    const cleanName = groupNameInput.trim()
    if (!cleanName) {
      setGroupError(t('xmailPim.settings.abGroupNameLabel'))
      return
    }
    setGroupSaving(true)
    setGroupError(null)
    try {
      if (editingGroup) {
        await updateContactGroup(
          editingGroup.name,
          cleanName,
          editingGroup.contactIds,
          editingGroup.revision,
        )
      } else {
        await createContactGroup(cleanName, [], groupsSnapshot.revision)
      }
      pushToast({ title: t('xmailPim.settings.abGroupSaved'), description: cleanName, tone: 'ok' })
      setGroupDialogOpen(false)
      await loadAll()
    } catch (err) {
      setGroupError(err instanceof Error ? err.message : t('states.errorDefaultBody'))
    } finally {
      setGroupSaving(false)
    }
  }

  const handleCopy = async (value: string) => {
    try {
      await navigator.clipboard.writeText(value)
      pushToast({ title: t('xmailPim.pim.copied'), description: value, tone: 'ok' })
    } catch {
      pushToast({ title: t('xmailPim.pim.copyFailed'), tone: 'warn' })
    }
  }

  const timezoneOptions = useMemo(() => {
    const set = new Set(COMMON_TIMEZONES)
    if (calTimezone) set.add(calTimezone)
    return [...set].map(tz => ({ value: tz, label: tz }))
  }, [calTimezone])

  const calendarColumns = useMemo<DataTableColumn<PimCalendar>[]>(() => [
    {
      id: 'name',
      header: t('xmailPim.settings.calColName'),
      mobileRole: 'primary',
      sortValue: row => row.name,
      cell: row => {
        const preset = resolveCalendarColorPreset(row.color)
        return (
          <div className="flex items-center gap-2.5 min-w-0">
            <span className={`size-3 rounded-pill shrink-0 ${preset.dotClass}`} aria-hidden="true" />
            <div className="min-w-0">
              <div className="font-semibold text-text truncate">{row.name}</div>
              {!row.canManage && (
                <div className="text-[12px] leading-[18px] text-muted">
                  <Bdi>{row.owner}</Bdi>
                </div>
              )}
            </div>
          </div>
        )
      },
    },
    {
      id: 'timezone',
      header: t('xmailPim.settings.calColTimezone'),
      mobileRole: 'secondary',
      sortValue: row => row.timezone,
      cell: row => <Bdi className="font-mono text-[13px] leading-[20px] text-text-2">{row.timezone}</Bdi>,
    },
    {
      id: 'events',
      header: t('xmailPim.settings.calColEvents'),
      align: 'end',
      numeric: true,
      mobileRole: 'metric',
      sortValue: row => row.events.length,
      cell: row => (
        <span className="tabular-nums font-medium text-text">
          {formatNumber(row.events.length, locale)}
        </span>
      ),
    },
    {
      id: 'shares',
      header: t('xmailPim.settings.calColShares'),
      align: 'end',
      numeric: true,
      sortValue: row => row.shares.length,
      cell: row => (
        <span className="tabular-nums text-text-2">
          {formatNumber(row.shares.length, locale)}
        </span>
      ),
    },
    {
      id: 'access',
      header: t('xmailPim.settings.calColAccess'),
      cell: row => (
        row.canManage
          ? <StatusBadge tone="ok" label={t('xmailPim.pim.owner')} />
          : row.canWrite
            ? <StatusBadge tone="info" label={t('xmailPim.pim.readWrite')} />
            : <StatusBadge tone="neutral" label={t('xmailPim.pim.readOnly')} />
      ),
    },
  ], [t, locale])

  const calendarActions = useMemo<readonly RowAction<PimCalendar>[]>(() => [
    {
      id: 'menu',
      action: row => (
        <ActionMenu
          label={`${t('common.actions')}: ${row.name}`}
          items={[
            ...(row.canManage
              ? [
                  {
                    id: 'edit',
                    label: t('common.edit'),
                    onSelect: () => openEditCalendar(row),
                  },
                  {
                    id: 'share',
                    label: t('xmailPim.settings.calShareAction'),
                    icon: <Share2 className="size-4" />,
                    onSelect: () => {
                      setShareTarget(row)
                      setShareRecipient('')
                      setSharePermission('read')
                      setShareError(null)
                    },
                  },
                ]
              : []),
            {
              id: 'export',
              label: t('xmailPim.cal.exportIcs'),
              icon: <Download className="size-4" />,
              onSelect: () => {
                void exportCalendarIcs(row.id).then((res) => {
                  const slug = row.name.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '') || 'calendar'
                  downloadTextFile(res.ics, `${slug}.ics`, 'text/calendar;charset=utf-8')
                  pushToast({
                    title: t('xmailPim.cal.icsExported', { count: formatNumber(res.eventsCount, locale) }),
                    tone: 'ok',
                  })
                }).catch((err: unknown) => {
                  pushToast({
                    title: t('states.actionFailed', { action: t('xmailPim.pim.copy') }),
                    description: err instanceof Error ? err.message : t('states.errorDefaultBody'),
                    tone: 'bad',
                  })
                })
              },
            },
            ...(row.canManage
              ? [{
                  id: 'delete',
                  label: t('common.delete'),
                  icon: <Trash2 className="size-4" />,
                  destructive: true,
                  onSelect: () => setDeleteCalTarget(row),
                }]
              : []),
          ]}
        />
      ),
    },
  ], [t, locale, pushToast])

  const groupColumns = useMemo<DataTableColumn<PimContactGroup>[]>(() => [
    {
      id: 'name',
      header: t('xmailPim.settings.abGroupNameLabel'),
      mobileRole: 'primary',
      sortValue: row => row.name,
      cell: row => <span className="font-semibold text-text">{row.name}</span>,
    },
    {
      id: 'members',
      header: t('xmailPim.settings.abGroupMembersCol'),
      align: 'end',
      numeric: true,
      mobileRole: 'metric',
      sortValue: row => row.contactIds.length,
      cell: row => (
        <span className="tabular-nums font-medium text-text">
          {formatNumber(row.contactIds.length, locale)}
        </span>
      ),
    },
  ], [t, locale])

  const groupActions = useMemo<readonly RowAction<PimContactGroup>[]>(() => [
    {
      id: 'menu',
      action: row => (
        <ActionMenu
          label={`${t('common.actions')}: ${row.name}`}
          items={[
            {
              id: 'rename',
              label: t('xmailPim.settings.abRenameGroup'),
              onSelect: () => openRenameGroup(row),
            },
            {
              id: 'delete',
              label: t('common.delete'),
              icon: <Trash2 className="size-4" />,
              destructive: true,
              onSelect: () => setDeleteGroupTarget(row),
            },
          ]}
        />
      ),
    },
  ], [t, locale])

  const secondaryActions = useMemo(() => [
    {
      id: 'refresh',
      label: t('common.refresh'),
      icon: <RefreshCw className="size-4" />,
      onSelect: () => {
        void loadAll()
      },
    },
    ...(groupsSnapshot
      ? [{
          id: 'create-group',
          label: t('xmailPim.settings.abCreateGroup'),
          icon: <FolderPlus className="size-4" />,
          onSelect: () => {
            setActiveTab('addressbooks')
            openCreateGroup()
          },
        }]
      : []),
  ], [t, loadAll, groupsSnapshot])

  const readFailure = loadError ?? groupsError ?? davError
  const capabilityState = readFailure ? (readFailure.hostGated ? 'host-gated' : 'unavailable') : (page.disposition ?? 'verified')

  const davEndpoints = useMemo(() => {
    if (!davConfig) return []
    return [
      { id: 'server', label: t('xmailPim.settings.syncServerUrl'), value: davConfig.server },
      { id: 'principal', label: t('xmailPim.settings.syncPrincipalUrl'), value: davConfig.principal },
      { id: 'caldav', label: t('xmailPim.settings.syncCaldavUrl'), value: davConfig.calendar },
      { id: 'carddav', label: t('xmailPim.settings.syncCarddavUrl'), value: davConfig.addressBook },
    ]
  }, [davConfig, t])

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={[{ label: sectionTitle }, { label: pageTitle }]}
        statusPill={!loading && <LiveReadState state={stale ? 'unavailable' : capabilityState} detail={stale ? t('states.stale') : undefined} />}
        primaryAction={{
          label: t('xmailPim.settings.createCalendar'),
          icon: <Plus className="size-4" />,
          disabled: loading || !calWorkspace,
          onClick: openCreateCalendar,
        }}
        secondaryActions={secondaryActions}
      />

      {loading && !calWorkspace ? (
        <Card>
          <div className="space-y-4" aria-busy="true">
            <Skeleton heightClass="h-10" widthClass="w-72" />
            <Skeleton heightClass="h-64" widthClass="w-full" />
          </div>
        </Card>
      ) : loadError && !calWorkspace ? (
        <Card>
          <ErrorState
            message={loadError.message}
            unknownOutcome={loadError.unknownOutcome}
            hostGated={loadError.hostGated}
            onRetry={() => {
              void loadAll()
            }}
          />
        </Card>
      ) : (
        <Tabs
          value={activeTab}
          onValueChange={setActiveTab}
          items={[
            {
              value: 'calendars',
              label: t('xmailPim.settings.tabCalendars'),
              content: (
                <DataTable
                  rows={calWorkspace?.calendars ?? []}
                  columns={calendarColumns}
                  rowActions={calendarActions}
                  getRowId={row => row.id}
                  getRowLabel={row => row.name}
                  searchable
                  pageSize={25}
                />
              ),
            },
            {
              value: 'addressbooks',
              label: t('xmailPim.settings.tabAddressBooks'),
              content: (
                <div className="space-y-6">
                  {groupsError && (
                    <ErrorState
                      tone="warn"
                      title={t('states.partialDataTitle')}
                      message={groupsError.message}
                      unknownOutcome={groupsError.unknownOutcome}
                      hostGated={groupsError.hostGated}
                      onRetry={loadAll}
                    />
                  )}
                  <Columns split="8:4">
                    {groupsSnapshot && (
                      <DataTable
                        rows={groupsSnapshot.groups}
                        columns={groupColumns}
                        rowActions={groupActions}
                        getRowId={row => row.name}
                        getRowLabel={row => row.name}
                        searchable
                        pageSize={25}
                        emptyTitle={t('xmailPim.contacts.noGroups')}
                        emptyAction={
                          <Button
                            variant="primary"
                            size="sm"
                            leadingIcon={<Plus className="size-4" />}
                            onClick={openCreateGroup}
                          >
                            {t('xmailPim.settings.abCreateGroup')}
                          </Button>
                        }
                      />
                    )}
                    <Card>
                      <CardHeader
                        title={t('xmailPim.settings.abPrimaryTitle')}
                        actions={
                          groupsSnapshot ? (
                            <Button
                              variant="secondary"
                              size="sm"
                              leadingIcon={<FolderPlus className="size-4" />}
                              onClick={openCreateGroup}
                            >
                              {t('xmailPim.settings.abCreateGroup')}
                            </Button>
                          ) : undefined
                        }
                      />
                      <CardBody>
                        <div className="grid gap-4 @min-[36rem]/page:grid-cols-3 @min-[50rem]/page:grid-cols-1">
                          <div className="space-y-1">
                            <div className="text-[12px] leading-[18px] text-muted">{t('xmailPim.settings.abPrimaryTitle')}</div>
                            <div className="text-[14px] leading-[22px] font-semibold text-text">
                              {t('xmailPim.settings.abPrimaryName')}
                            </div>
                          </div>
                          {groupsSnapshot && (
                            <>
                              <div className="space-y-1">
                                <div className="text-[12px] leading-[18px] text-muted">{t('xmailPim.settings.abCapacityLabel')}</div>
                                <div className="text-[14px] leading-[22px] font-semibold text-text tabular-nums">
                                  <Bdi>
                                    {`${formatNumber(groupsSnapshot.capacity.ownedContacts, locale)} / ${formatNumber(groupsSnapshot.capacity.maxContacts, locale)}`}
                                  </Bdi>
                                </div>
                              </div>
                              <div className="space-y-1">
                                <div className="text-[12px] leading-[18px] text-muted">{t('xmailPim.settings.abGroupsTitle')}</div>
                                <div className="text-[14px] leading-[22px] font-semibold text-text tabular-nums">
                                  <Bdi>
                                    {`${formatNumber(groupsSnapshot.capacity.groups, locale)} / ${formatNumber(groupsSnapshot.capacity.maxGroups, locale)}`}
                                  </Bdi>
                                </div>
                              </div>
                            </>
                          )}
                        </div>
                      </CardBody>
                    </Card>
                  </Columns>
                </div>
              ),
            },
            {
              value: 'sync',
              label: t('xmailPim.settings.tabSync'),
              content: (
                <Card>
                  <CardHeader
                    title={t('xmailPim.settings.tabSync')}
                    actions={
                      davConfig ? (
                        davConfig.server ? (
                          <StatusBadge tone="ok" label={t('xmailPim.settings.syncActive')} />
                        ) : (
                          <StatusBadge tone="warn" label={t('xmailPim.settings.syncPendingCert')} />
                        )
                      ) : undefined
                    }
                  />
                  <CardBody>
                    {!davConfig ? (
                      <ErrorState
                        tone="warn"
                        title={t('states.partialDataTitle')}
                        message={davError?.message ?? t('states.errorDefaultBody')}
                        unknownOutcome={davError?.unknownOutcome}
                        hostGated={davError?.hostGated}
                        onRetry={loadAll}
                      />
                    ) : (
                      <div className="space-y-6">
                        {!davConfig.server && (
                          <div className="rounded-control border border-warn-line bg-warn-soft p-4 text-[14px] leading-[22px] text-text">
                            {t('xmailPim.settings.syncPendingCertDesc')}
                          </div>
                        )}

                        <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
                          <div className="rounded-control border border-line bg-subtle p-4 space-y-1">
                            <div className="text-[12px] leading-[18px] text-muted">{t('xmailPim.settings.syncAccountLabel')}</div>
                            <div className="text-[14px] leading-[22px] font-mono font-semibold text-text">
                              <Bdi>{davConfig.login}</Bdi>
                            </div>
                          </div>
                          <div className="rounded-control border border-line bg-subtle p-4 space-y-1">
                            <div className="text-[12px] leading-[18px] text-muted">{t('xmailPim.settings.syncPortLabel')}</div>
                            <div className="text-[14px] leading-[22px] font-mono font-semibold text-text tabular-nums">
                              <Bdi>{String(davConfig.port)}</Bdi>
                            </div>
                          </div>
                          <div className="rounded-control border border-line bg-subtle p-4 space-y-1">
                            <div className="text-[12px] leading-[18px] text-muted">{t('xmailPim.settings.syncAuthLabel')}</div>
                            <div className="text-[14px] leading-[22px] text-text">
                              {t('xmailPim.settings.syncAuthValue')}
                            </div>
                          </div>
                          <div className="rounded-control border border-line bg-subtle p-4 space-y-1">
                            <div className="text-[12px] leading-[18px] text-muted">{t('xmailPim.settings.syncDiscoveryLabel')}</div>
                            <div className="text-[14px] leading-[22px] text-text">
                              <Bdi>{t('xmailPim.settings.syncDiscoveryValue')}</Bdi>
                            </div>
                          </div>
                        </div>

                        {davConfig.server && (
                          <div className="grid gap-3 @min-[50rem]/page:grid-cols-2">
                            {davEndpoints.map((entry) => (
                              <div
                                key={entry.id}
                                className="rounded-control border border-line bg-surface p-3 flex flex-wrap items-center justify-between gap-3"
                              >
                                <div className="min-w-0 flex-1 space-y-1">
                                  <div className="text-[12px] leading-[18px] font-medium text-muted">
                                    {entry.label}
                                  </div>
                                  <div className="text-[13px] leading-[20px] font-mono text-text wrap-anywhere">
                                    <Bdi>{entry.value ?? '—'}</Bdi>
                                  </div>
                                </div>
                                {entry.value && (
                                  <Button
                                    variant="secondary"
                                    size="sm"
                                    leadingIcon={<Copy className="size-3.5" />}
                                    onClick={() => {
                                      void handleCopy(entry.value!)
                                    }}
                                  >
                                    {t('xmailPim.pim.copy')}
                                  </Button>
                                )}
                              </div>
                            ))}
                          </div>
                        )}

                        {davConfig.profile && (
                          <div className="pt-4 border-t border-line flex flex-wrap items-center justify-between gap-4">
                            <p className="text-[13px] leading-[20px] text-muted">
                              {t('xmailPim.settings.syncDownloadProfileHint')}
                            </p>
                            <a
                              href={davConfig.profile}
                              download="calendars-contacts.mobileconfig"
                              className="ds-btn ds-btn--secondary shrink-0"
                            >
                              <Download className="size-4" aria-hidden="true" />
                              <span>{t('xmailPim.settings.syncDownloadProfile')}</span>
                            </a>
                          </div>
                        )}
                      </div>
                    )}
                  </CardBody>
                </Card>
              ),
            },
          ]}
        />
      )}

      {/* Create / Edit Calendar Drawer */}
      <Drawer
        open={calDrawerOpen}
        onOpenChange={(next) => {
          if (!calSaving) setCalDrawerOpen(next)
        }}
        title={editingCalendar ? t('xmailPim.settings.editCalendar') : t('xmailPim.settings.createCalendar')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setCalDrawerOpen(false)} disabled={calSaving}>
              {t('common.cancel')}
            </Button>
            <Button
              variant="primary"
              loading={calSaving}
              disabled={calSaving}
              onClick={() => {
                void handleSaveCalendar()
              }}
            >
              {calSaving ? t('common.saving') : t('common.save')}
            </Button>
          </>
        }
      >
        <Form
          className="ds-form"
          onSubmit={(e) => {
            void handleSaveCalendar(e)
          }}
        >
          {calFormError && <ErrorState message={calFormError} />}

          <Field label={t('xmailPim.settings.calNameLabel')} required>
            {({ id }) => (
              <Input
                id={id}
                value={calName}
                onChange={(e) => setCalName(e.target.value)}
                placeholder={t('xmailPim.settings.calNamePlaceholder')}
                disabled={calSaving}
                maxLength={200}
                autoFocus
              />
            )}
          </Field>

          <div className="ds-field">
            <span className="text-[14px] leading-[22px] font-medium text-text">
              {t('xmailPim.settings.calColorLabel')}
            </span>
            <div className="grid grid-cols-2 sm:grid-cols-3 gap-2">
              {CALENDAR_COLOR_PRESETS.map((preset) => {
                const selected = resolveCalendarColorPreset(calColor).id === preset.id
                return (
                  <button
                    key={preset.id}
                    type="button"
                    aria-pressed={selected}
                    onClick={() => setCalColor(preset.oklch)}
                    disabled={calSaving}
                    className={`min-h-[40px] px-3 py-2 rounded-control border flex items-center justify-between gap-2 text-[13px] leading-[20px] cursor-pointer ${
                      selected
                        ? `${preset.badgeClass} font-semibold`
                        : 'bg-surface border-line text-text hover:bg-subtle'
                    }`}
                  >
                    <span className="flex items-center gap-2">
                      <span className={`size-3 rounded-pill ${preset.dotClass}`} aria-hidden="true" />
                      <span>{t(COLOR_LABEL_KEYS[preset.id])}</span>
                    </span>
                    {selected && <Check className="size-3.5 shrink-0" aria-hidden="true" />}
                  </button>
                )
              })}
            </div>
          </div>

          <Field label={t('xmailPim.settings.calTimezoneLabel')} required>
            {({ id }) => (
              <Select
                id={id}
                value={calTimezone}
                onValueChange={setCalTimezone}
                options={timezoneOptions}
                disabled={calSaving}
              />
            )}
          </Field>
        </Form>
      </Drawer>

      {/* Share Calendar Drawer */}
      <Drawer
        open={Boolean(shareTarget)}
        onOpenChange={(next) => {
          if (!next && !shareBusy) setShareTarget(null)
        }}
        title={shareTarget ? `${t('xmailPim.settings.calShareTitle')}: ${shareTarget.name}` : t('xmailPim.settings.calShareTitle')}
        description={t('xmailPim.settings.calShareDesc')}
        footer={
          <Button variant="secondary" onClick={() => setShareTarget(null)} disabled={shareBusy}>
            {t('common.close')}
          </Button>
        }
      >
        {shareTarget && (
          <div className="space-y-6">
            {shareError && <ErrorState message={shareError} />}

            <Form
              className="ds-form"
              onSubmit={(e) => {
                void handleAddShare(e)
              }}
            >
              <Field label={t('xmailPim.settings.calShareRecipient')} required>
                {({ id }) => (
                  <Input
                    id={id}
                    type="email"
                    value={shareRecipient}
                    onChange={(e) => setShareRecipient(e.target.value)}
                    placeholder={t('xmailPim.settings.calShareRecipientPlaceholder')}
                    technicalLtr
                    disabled={shareBusy}
                  />
                )}
              </Field>

              <Field label={t('xmailPim.settings.calSharePermission')} required>
                {({ id }) => (
                  <Select
                    id={id}
                    value={sharePermission}
                    onValueChange={(val) => setSharePermission(val as 'read' | 'read-write')}
                    options={[
                      { value: 'read', label: t('xmailPim.pim.readOnly') },
                      { value: 'read-write', label: t('xmailPim.pim.readWrite') },
                    ]}
                    disabled={shareBusy}
                  />
                )}
              </Field>

              <div className="flex justify-end">
                <Button type="submit" variant="primary" loading={shareBusy} disabled={shareBusy}>
                  {t('common.save')}
                </Button>
              </div>
            </Form>

            <div className="pt-4 border-t border-line space-y-3">
              {shareTarget.shares.length === 0 ? (
                <p className="text-[13px] leading-[20px] text-muted">
                  {t('xmailPim.settings.calShareEmpty')}
                </p>
              ) : (
                shareTarget.shares.map((share) => (
                  <div
                    key={share.principal}
                    className="rounded-control border border-line bg-subtle p-3 flex flex-wrap items-center justify-between gap-2"
                  >
                    <div className="min-w-0 space-y-1">
                      <div className="text-[13px] leading-[20px] font-semibold text-text">
                        <Bdi>{share.principal}</Bdi>
                      </div>
                      <div className="flex flex-wrap items-center gap-2">
                        <StatusBadge
                          tone={share.permission === 'read-write' ? 'info' : 'neutral'}
                          label={share.permission === 'read-write' ? t('xmailPim.pim.readWrite') : t('xmailPim.pim.readOnly')}
                        />
                        {share.effective === false && (
                          <StatusBadge tone="warn" label={t('xmailPim.settings.calShareEffectivePending')} />
                        )}
                      </div>
                    </div>
                    <Button
                      variant="danger"
                      size="sm"
                      disabled={shareBusy}
                      onClick={() => {
                        void handleRevokeShare(share.principal)
                      }}
                    >
                      {t('xmailPim.settings.calRevoke')}
                    </Button>
                  </div>
                ))
              )}
            </div>
          </div>
        )}
      </Drawer>

      {/* Delete Calendar Confirm */}
      {deleteCalTarget && (
        <ConfirmDialog
          reversible={false}
          open={Boolean(deleteCalTarget)}
          onOpenChange={(next) => {
            if (!next) setDeleteCalTarget(null)
          }}
          title={t('xmailPim.settings.calDeleteTitle')}
          description={t('xmailPim.settings.calDeleteBody')}
          targetLabel={deleteCalTarget.name}
          confirmLabel={t('common.delete')}
          destructive
          onConfirm={async () => {
            await deleteCalendar(deleteCalTarget.id, deleteCalTarget.revision || undefined)
            pushToast({
              title: t('xmailPim.settings.calDeleted'),
              description: deleteCalTarget.name,
              tone: 'ok',
            })
            setDeleteCalTarget(null)
            await loadAll()
          }}
        />
      )}

      {/* Create / Rename Contact Group Dialog */}
      <Dialog
        open={groupDialogOpen}
        onOpenChange={(next) => {
          if (!groupSaving) setGroupDialogOpen(next)
        }}
        title={editingGroup ? t('xmailPim.settings.abRenameGroup') : t('xmailPim.settings.abCreateGroup')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setGroupDialogOpen(false)} disabled={groupSaving}>
              {t('common.cancel')}
            </Button>
            <Button
              variant="primary"
              loading={groupSaving}
              disabled={groupSaving}
              onClick={() => {
                void handleSaveGroup()
              }}
            >
              {groupSaving ? t('common.saving') : t('common.save')}
            </Button>
          </>
        }
      >
        <Form
          className="ds-form"
          onSubmit={(e) => {
            void handleSaveGroup(e)
          }}
        >
          {groupError && <ErrorState message={groupError} />}
          <Field label={t('xmailPim.settings.abGroupNameLabel')} required>
            {({ id }) => (
              <Input
                id={id}
                value={groupNameInput}
                onChange={(e) => setGroupNameInput(e.target.value)}
                disabled={groupSaving}
                maxLength={64}
                autoFocus
              />
            )}
          </Field>
        </Form>
      </Dialog>

      {/* Delete Contact Group Confirm */}
      {deleteGroupTarget && (
        <ConfirmDialog
          reversible={false}
          open={Boolean(deleteGroupTarget)}
          onOpenChange={(next) => {
            if (!next) setDeleteGroupTarget(null)
          }}
          title={t('xmailPim.settings.abDeleteGroupTitle')}
          description={t('xmailPim.settings.abDeleteGroupBody')}
          targetLabel={deleteGroupTarget.name}
          confirmLabel={t('common.delete')}
          destructive
          onConfirm={async () => {
            await deleteContactGroup(deleteGroupTarget.name, deleteGroupTarget.revision)
            pushToast({
              title: t('xmailPim.settings.abGroupDeleted'),
              description: deleteGroupTarget.name,
              tone: 'ok',
            })
            setDeleteGroupTarget(null)
            await loadAll()
          }}
        />
      )}
    </div>
  )
}
