import {
  Bell,
  Calendar as CalendarIcon,
  ChevronLeft,
  ChevronRight,
  Download,
  MapPin,
  Plus,
  RefreshCw,
  Repeat,
  Settings,
  Upload,
  Users,
} from 'lucide-react'
import { useMemo, useState } from 'react'
import { useNavigate } from 'react-router'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card } from '../../../components/Card.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { EmptyState } from '../../../components/EmptyState.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { Skeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { ApiError } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import type { WorkspaceViewProps } from '../../WorkspaceView.tsx'
import { EventDrawer } from './EventDrawer.tsx'
import {
  dateFromDayNumber,
  downloadTextFile,
  expandEventsForRange,
  exportCalendarIcs,
  fetchCalendarsWorkspace,
  importCalendarIcs,
  isoDateFromDayNumber,
  monthGridRange,
  resolveCalendarColorPreset,
  resolveViewerTimezone,
  shiftMonthDayNumber,
  todayDayNumber,
  weekRange,
  ymdFromDayNumber,
  type CalendarOccurrence,
  type PimCalendar,
  type PimCalendarEvent,
} from './pim-api.ts'
import {
  formatAsciiTimeMinutes,
  formatDayMonthYear,
  formatMonthYearTitle,
  formatWeekdayName,
} from './pim-i18n.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import './messages.ts'

type CalendarViewMode = 'month' | 'week' | 'agenda'

export function CalendarPage({ surface, section, page }: WorkspaceViewProps) {
  const navigate = useNavigate()
  const { locale, t, tPage, tSection } = useI18n()
  const { pushToast } = useToast()

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)
  const viewerZone = useMemo(() => resolveViewerTimezone(), [])
  const todayDay = useMemo(() => todayDayNumber(), [])

  const { data: workspace, loading, error, stale, reload: loadWorkspace } = useLiveResource(() => fetchCalendarsWorkspace())
  const loadError: { readonly message: string; readonly unknownOutcome: boolean; readonly hostGated: boolean } | null = !error
    ? null
    : error instanceof ApiError
      ? {
          message: error.reason === 'dav_store_too_large' ? t('xmailPim.pim.tooLargeError') : error.message,
          unknownOutcome: error.unknownOutcome,
          hostGated: error.hostGated,
        }
      : { message: t('states.errorDefaultBody'), unknownOutcome: false, hostGated: false }

  const [viewMode, setViewMode] = useState<CalendarViewMode>('month')
  const [anchorDay, setAnchorDay] = useState<number>(() => todayDayNumber())
  const [selectedDay, setSelectedDay] = useState<number>(() => todayDayNumber())
  const [calendarFilter, setCalendarFilter] = useState<string>('__all__')

  const [drawerOpen, setDrawerOpen] = useState(false)
  const [drawerDate, setDrawerDate] = useState<string>(() => isoDateFromDayNumber(todayDayNumber()))
  const [editingEvent, setEditingEvent] = useState<{ readonly calendar: PimCalendar; readonly event: PimCalendarEvent } | null>(null)

  const [importOpen, setImportOpen] = useState(false)
  const [importTargetId, setImportTargetId] = useState('')
  const [importIcsText, setImportIcsText] = useState('')
  const [importing, setImporting] = useState(false)
  const [importError, setImportError] = useState<string | null>(null)

  const calendars = workspace?.calendars ?? []
  const writableCalendars = useMemo(() => calendars.filter(cal => cal.canWrite), [calendars])

  const visibleCalendars = useMemo(() => {
    if (calendarFilter === '__all__') return calendars
    return calendars.filter(cal => cal.id === calendarFilter)
  }, [calendars, calendarFilter])

  const activeRange = useMemo(() => {
    if (viewMode === 'week') return weekRange(anchorDay)
    return monthGridRange(anchorDay)
  }, [viewMode, anchorDay])

  const occurrences = useMemo(
    () => expandEventsForRange(visibleCalendars, activeRange.first, activeRange.last, viewerZone),
    [visibleCalendars, activeRange.first, activeRange.last, viewerZone],
  )

  const occurrencesByDay = useMemo(() => {
    const map = new Map<number, CalendarOccurrence[]>()
    for (const occ of occurrences) {
      for (let d = Math.max(activeRange.first, occ.placement.startDay); d <= Math.min(activeRange.last, occ.placement.endDay); d++) {
        const list = map.get(d)
        if (list) list.push(occ)
        else map.set(d, [occ])
      }
    }
    return map
  }, [occurrences, activeRange.first, activeRange.last])

  const anchorMonthPrefix = useMemo(() => ymdFromDayNumber(anchorDay).slice(0, 6), [anchorDay])

  const periodLabel = useMemo(() => {
    if (viewMode === 'week') {
      const r = weekRange(anchorDay)
      return `${formatDayMonthYear(dateFromDayNumber(r.first), locale)} – ${formatDayMonthYear(dateFromDayNumber(r.last), locale)}`
    }
    return formatMonthYearTitle(dateFromDayNumber(anchorDay), locale)
  }, [viewMode, anchorDay, locale])

  const handleShiftPeriod = (delta: number) => {
    if (viewMode === 'week') {
      const next = anchorDay + delta * 7
      setAnchorDay(next)
      setSelectedDay(next)
    } else {
      const next = shiftMonthDayNumber(anchorDay, delta)
      setAnchorDay(next)
      setSelectedDay(next)
    }
  }

  const handleToday = () => {
    setAnchorDay(todayDay)
    setSelectedDay(todayDay)
  }

  const openCreateEvent = (dayNum?: number) => {
    const targetDay = dayNum ?? selectedDay
    setEditingEvent(null)
    setDrawerDate(isoDateFromDayNumber(targetDay))
    setDrawerOpen(true)
  }

  const openEditEvent = (occ: CalendarOccurrence) => {
    setEditingEvent({ calendar: occ.calendar, event: occ.event })
    setDrawerOpen(true)
  }

  const handleCalendarSaved = () => {
    void loadWorkspace()
  }

  const handleExportActiveCalendar = async () => {
    const target =
      (calendarFilter !== '__all__' ? calendars.find(c => c.id === calendarFilter) : null) ??
      calendars[0]
    if (!target) return
    try {
      const res = await exportCalendarIcs(target.id)
      const slug = target.name.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '') || 'calendar'
      downloadTextFile(`${slug}.ics`, res.ics, 'text/calendar;charset=utf-8')
      pushToast({
        title: t('xmailPim.cal.icsExported', { count: formatNumber(res.eventsCount, locale) }),
        tone: 'ok',
      })
    } catch (err) {
      pushToast({
        title: t('states.actionFailed', { action: t('xmailPim.cal.exportIcs') }),
        description: err instanceof Error ? err.message : t('states.errorDefaultBody'),
        tone: 'bad',
      })
    }
  }

  const handleOpenImport = () => {
    const target =
      (calendarFilter !== '__all__' ? writableCalendars.find(c => c.id === calendarFilter) : null) ??
      writableCalendars[0]
    setImportTargetId(target?.id ?? '')
    setImportIcsText('')
    setImportError(null)
    setImportOpen(true)
  }

  const handleImportSubmit = async () => {
    const target = writableCalendars.find(c => c.id === importTargetId)
    if (!target || importing) return
    if (!importIcsText.trim()) {
      setImportError(t('xmailPim.cal.icsRequired'))
      return
    }
    setImporting(true)
    setImportError(null)
    try {
      const res = await importCalendarIcs(target.id, {
        ics: importIcsText,
        expectedRevision: target.revision,
      })
      await loadWorkspace()
      setImportOpen(false)
      pushToast({
        title: t('xmailPim.cal.icsImported', { count: formatNumber(res.importedCount, locale) }),
        tone: 'ok',
      })
    } catch (err) {
      setImportError(err instanceof Error ? err.message : t('states.errorDefaultBody'))
    } finally {
      setImporting(false)
    }
  }

  const formatOccurrenceTime = (occ: CalendarOccurrence): string => {
    if (occ.placement.allDay) return t('xmailPim.cal.allDay')
    return `${formatAsciiTimeMinutes(occ.placement.startMinutes)}–${formatAsciiTimeMinutes(occ.placement.endMinutes)}`
  }

  const reminderLabel = (lead: CalendarOccurrence['parsed']['reminder']): string => {
    if (lead === '5m') return t('xmailPim.cal.reminder5m')
    if (lead === '15m') return t('xmailPim.cal.reminder15m')
    if (lead === '30m') return t('xmailPim.cal.reminder30m')
    if (lead === '1h') return t('xmailPim.cal.reminder1h')
    if (lead === '1d') return t('xmailPim.cal.reminder1d')
    return ''
  }

  const recurrenceLabel = (rule: CalendarOccurrence['parsed']['recurrence']): string => {
    if (rule === 'daily') return t('xmailPim.cal.recurrenceDaily')
    if (rule === 'weekly') return t('xmailPim.cal.recurrenceWeekly')
    if (rule === 'monthly') return t('xmailPim.cal.recurrenceMonthly')
    if (rule === 'yearly') return t('xmailPim.cal.recurrenceYearly')
    return ''
  }

  const secondaryActions = useMemo(() => [
    {
      id: 'refresh',
      label: t('common.refresh'),
      icon: <RefreshCw className="size-4" />,
      onSelect: () => {
        void loadWorkspace()
      },
    },
    {
      id: 'import-ics',
      label: t('xmailPim.cal.importIcs'),
      icon: <Upload className="size-4" />,
      disabled: writableCalendars.length === 0,
      onSelect: handleOpenImport,
    },
    {
      id: 'export-ics',
      label: t('xmailPim.cal.exportIcs'),
      icon: <Download className="size-4" />,
      disabled: calendars.length === 0,
      onSelect: () => {
        void handleExportActiveCalendar()
      },
    },
    {
      id: 'settings',
      label: t('xmailPim.cal.manageCalendars'),
      icon: <Settings className="size-4" />,
      onSelect: () => {
        void navigate('/mail/settings/calendars')
      },
    },
  ], [t, loadWorkspace, writableCalendars.length, calendars.length, navigate])

  const monthDays = useMemo(() => {
    const list: number[] = []
    for (let d = activeRange.first; d <= activeRange.last; d++) list.push(d)
    return list
  }, [activeRange.first, activeRange.last])

  const weekDays = useMemo(() => {
    const r = weekRange(anchorDay)
    const list: number[] = []
    for (let d = r.first; d <= r.last; d++) list.push(d)
    return list
  }, [anchorDay])

  const selectedDayEvents = useMemo(
    () => occurrencesByDay.get(selectedDay) ?? [],
    [occurrencesByDay, selectedDay],
  )

  const agendaDays = useMemo(() => {
    const grouped: { readonly day: number; readonly items: readonly CalendarOccurrence[] }[] = []
    for (let d = activeRange.first; d <= activeRange.last; d++) {
      const items = occurrencesByDay.get(d)
      if (items && items.length > 0) {
        grouped.push({ day: d, items })
      }
    }
    return grouped
  }, [activeRange.first, activeRange.last, occurrencesByDay])

  const capabilityState = loadError ? (loadError.hostGated ? 'host-gated' : 'unavailable') : (page.disposition ?? 'verified')

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={[{ label: sectionTitle }, { label: pageTitle }]}
        statusPill={!loading && <LiveReadState state={stale ? 'unavailable' : capabilityState} detail={stale ? t('states.stale') : undefined} />}
        primaryAction={{
          label: t('xmailPim.cal.newEvent'),
          icon: <Plus className="size-4" />,
          disabled: loading || writableCalendars.length === 0,
          onClick: () => openCreateEvent(),
        }}
        secondaryActions={secondaryActions}
      />

      {loading && !workspace ? (
        <Card>
          <div className="space-y-4" aria-busy="true">
            <Skeleton heightClass="h-10" widthClass="w-full" />
            <Skeleton heightClass="h-96" widthClass="w-full" />
          </div>
        </Card>
      ) : loadError && !workspace ? (
        <Card>
          <ErrorState
            message={loadError.message}
            unknownOutcome={loadError.unknownOutcome}
            hostGated={loadError.hostGated}
            onRetry={() => {
              void loadWorkspace()
            }}
          />
        </Card>
      ) : (
        <div className="space-y-4">
          {/* Single-row toolbar keeping primary calendar grid well within Y <= 260px */}
          <div className="ds-table-card">
            <div className="ds-table-toolbar">
              <div className="flex flex-wrap items-center gap-2">
                <Button
                  variant="secondary"
                  size="sm"
                  iconOnly
                  aria-label={t('xmailPim.cal.previousPeriod')}
                  onClick={() => handleShiftPeriod(-1)}
                >
                  <ChevronLeft className="size-4 rtl:-scale-x-100" aria-hidden="true" />
                </Button>
                <Button variant="secondary" size="sm" onClick={handleToday}>
                  {t('xmailPim.cal.today')}
                </Button>
                <Button
                  variant="secondary"
                  size="sm"
                  iconOnly
                  aria-label={t('xmailPim.cal.nextPeriod')}
                  onClick={() => handleShiftPeriod(1)}
                >
                  <ChevronRight className="size-4 rtl:-scale-x-100" aria-hidden="true" />
                </Button>
                <h2 className="ms-2 text-[16px] leading-[24px] font-semibold text-text tabular-nums">
                  <Bdi>{periodLabel}</Bdi>
                </h2>
              </div>

              <div className="flex flex-wrap items-center gap-3">
                <div className="min-w-0 sm:min-w-[180px]">
                  <Select
                    value={calendarFilter}
                    onValueChange={setCalendarFilter}
                    ariaLabel={t('xmailPim.cal.filterCalendar')}
                    options={[
                      { value: '__all__', label: t('xmailPim.cal.allCalendars') },
                      ...calendars.map(cal => ({
                        value: cal.id,
                        label: cal.canManage ? cal.name : `${cal.name} (${cal.owner})`,
                      })),
                    ]}
                  />
                </div>

                <div
                  role="group"
                  aria-label={pageTitle}
                  className="inline-flex max-w-full flex-wrap items-center gap-1 rounded-control border border-line bg-subtle p-1"
                >
                  {(['month', 'week', 'agenda'] as const).map((mode) => {
                    const active = viewMode === mode
                    const label =
                      mode === 'month'
                        ? t('xmailPim.cal.viewMonth')
                        : mode === 'week'
                          ? t('xmailPim.cal.viewWeek')
                          : t('xmailPim.cal.viewAgenda')
                    return (
                      <button
                        key={mode}
                        type="button"
                        aria-pressed={active}
                        onClick={() => setViewMode(mode)}
                        className={`min-h-11 sm:min-h-8 px-2 rounded-control text-[13px] leading-[20px] font-medium cursor-pointer transition-colors ${
                          active
                            ? 'bg-surface text-accent font-semibold shadow-xs'
                            : 'text-text-2 hover:text-text'
                        }`}
                      >
                        {label}
                      </button>
                    )
                  })}
                </div>
              </div>
            </div>

            {viewMode === 'month' && (
              <div>
                <div className="grid grid-cols-7 border-b border-line bg-subtle">
                  {[0, 1, 2, 3, 4, 5, 6].map((wd) => (
                    <div
                      key={wd}
                      className="px-2 py-2 text-center text-[12px] leading-[18px] font-semibold text-text-2 border-e border-line last:border-e-0"
                    >
                      {formatWeekdayName(wd, locale, 'short')}
                    </div>
                  ))}
                </div>

                <div className="grid grid-cols-7">
                  {monthDays.map((day) => {
                    const ymd = ymdFromDayNumber(day)
                    const inMonth = ymd.slice(0, 6) === anchorMonthPrefix
                    const isToday = day === todayDay
                    const isSelected = day === selectedDay
                    const dayItems = occurrencesByDay.get(day) ?? []
                    const dayNumText = String(Number(ymd.slice(6, 8)))

                    return (
                      <div
                        key={day}
                        className={`min-h-[56px] sm:min-h-[108px] border-b border-e border-line p-1.5 flex flex-col gap-1 ${
                          inMonth ? 'bg-surface' : 'bg-sunken'
                        } ${isSelected ? 'ring-2 ring-inset ring-accent' : ''}`}
                      >
                        <div className="flex items-center justify-between gap-1">
                          <button
                            type="button"
                            onClick={() => setSelectedDay(day)}
                            aria-label={formatDayMonthYear(dateFromDayNumber(day), locale)}
                            aria-pressed={isSelected}
                            className={`inline-flex items-center justify-center min-w-[28px] min-h-[28px] rounded-pill text-[12px] leading-[18px] font-semibold tabular-nums cursor-pointer ${
                              isToday
                                ? 'bg-accent-fill text-on-accent'
                                : inMonth
                                  ? 'text-text hover:bg-subtle'
                                  : 'text-muted hover:bg-subtle'
                            }`}
                          >
                            {dayNumText}
                          </button>

                          {writableCalendars.length > 0 && (
                            <button
                              type="button"
                              onClick={() => openCreateEvent(day)}
                              aria-label={`${t('xmailPim.cal.newEvent')} (${isoDateFromDayNumber(day)})`}
                              className="hidden sm:inline-flex items-center justify-center size-6 rounded-control text-muted hover:text-accent hover:bg-subtle cursor-pointer"
                            >
                              <Plus className="size-3.5" aria-hidden="true" />
                            </button>
                          )}
                        </div>

                        {/* Mobile compact dot summary */}
                        {dayItems.length > 0 && (
                          <div className="flex sm:hidden flex-wrap items-center justify-center gap-1 pt-0.5">
                            {dayItems.slice(0, 3).map((occ) => {
                              const preset = resolveCalendarColorPreset(occ.calendar.color)
                              return (
                                <span
                                  key={occ.key}
                                  className={`size-2 rounded-pill ${preset.dotClass}`}
                                  aria-hidden="true"
                                />
                              )
                            })}
                          </div>
                        )}

                        {/* Desktop event chips */}
                        <div className="hidden sm:flex flex-col gap-1">
                          {dayItems.slice(0, 3).map((occ) => {
                            const preset = resolveCalendarColorPreset(occ.calendar.color)
                            return (
                              <button
                                key={occ.key}
                                type="button"
                                onClick={() => openEditEvent(occ)}
                                className={`w-full text-start rounded-control border px-1.5 py-0.5 text-[12px] leading-[18px] truncate cursor-pointer flex items-center gap-1 ${preset.badgeClass}`}
                              >
                                <span className={`size-1.5 rounded-pill shrink-0 ${preset.dotClass}`} aria-hidden="true" />
                                {!occ.placement.allDay && (
                                  <Bdi className="font-mono text-[11px] tabular-nums shrink-0">
                                    {formatAsciiTimeMinutes(occ.placement.startMinutes)}
                                  </Bdi>
                                )}
                                <span className="truncate font-medium">{occ.event.summary}</span>
                              </button>
                            )
                          })}
                          {dayItems.length > 3 && (
                            <button
                              type="button"
                              onClick={() => {
                                setSelectedDay(day)
                                setViewMode('agenda')
                              }}
                              className="text-start px-1.5 text-[12px] leading-[18px] font-medium text-accent hover:underline cursor-pointer tabular-nums"
                            >
                              {t('xmailPim.cal.moreEvents', { count: formatNumber(dayItems.length - 3, locale) })}
                            </button>
                          )}
                        </div>
                      </div>
                    )
                  })}
                </div>
              </div>
            )}

            {viewMode === 'week' && (
              <div className="grid grid-cols-1 md:grid-cols-7">
                {weekDays.map((day) => {
                  const isToday = day === todayDay
                  const dayItems = occurrencesByDay.get(day) ?? []
                  const dateObj = dateFromDayNumber(day)
                  return (
                    <div key={day} className="flex flex-col min-h-[120px] md:min-h-[380px] border-b md:border-b-0 md:border-e border-line last:border-b-0 last:border-e-0">
                      <div className="flex items-center justify-between gap-2 px-3 py-2 bg-subtle border-b border-line">
                        <div className="flex items-center gap-2">
                          <span
                            className={`inline-flex items-center justify-center size-7 rounded-pill text-[12px] leading-[18px] font-bold tabular-nums ${
                              isToday ? 'bg-accent-fill text-on-accent' : 'text-text'
                            }`}
                          >
                            {String(dateObj.getUTCDate())}
                          </span>
                          <span className="text-[13px] leading-[20px] font-semibold text-text-2">
                            {formatWeekdayName(weekDays.indexOf(day), locale, 'short')}
                          </span>
                        </div>
                        {writableCalendars.length > 0 && (
                          <button
                            type="button"
                            onClick={() => openCreateEvent(day)}
                            aria-label={`${t('xmailPim.cal.newEvent')} (${isoDateFromDayNumber(day)})`}
                            className="inline-flex items-center justify-center min-w-[36px] min-h-[36px] rounded-control text-muted hover:text-accent hover:bg-surface cursor-pointer"
                          >
                            <Plus className="size-4" aria-hidden="true" />
                          </button>
                        )}
                      </div>

                      <div className="p-2 flex flex-col gap-2 flex-1">
                        {dayItems.length === 0 ? (
                          <span className="text-[12px] leading-[18px] text-muted px-1 py-2">
                            {t('common.none')}
                          </span>
                        ) : (
                          dayItems.map((occ) => {
                            const preset = resolveCalendarColorPreset(occ.calendar.color)
                            return (
                              <button
                                key={occ.key}
                                type="button"
                                onClick={() => openEditEvent(occ)}
                                className={`w-full text-start rounded-control border p-2 cursor-pointer flex flex-col gap-1 ${preset.badgeClass}`}
                              >
                                <div className="flex items-center justify-between gap-1">
                                  <Bdi className="text-[12px] leading-[18px] font-mono tabular-nums">
                                    {formatOccurrenceTime(occ)}
                                  </Bdi>
                                  {occ.parsed.recurrence !== 'none' && (
                                    <Repeat className="size-3 shrink-0" aria-hidden="true" />
                                  )}
                                </div>
                                <span className="text-[13px] leading-[20px] font-semibold text-text line-clamp-2">
                                  {occ.event.summary}
                                </span>
                                {occ.event.location && (
                                  <span className="text-[12px] leading-[18px] text-text-2 truncate flex items-center gap-1">
                                    <MapPin className="size-3 shrink-0" aria-hidden="true" />
                                    <span className="truncate">{occ.event.location}</span>
                                  </span>
                                )}
                              </button>
                            )
                          })
                        )}
                      </div>
                    </div>
                  )
                })}
              </div>
            )}

            {viewMode === 'agenda' && (
              <div className="p-4 sm:p-6">
                {agendaDays.length === 0 ? (
                  <EmptyState
                    icon={<CalendarIcon className="size-5" />}
                    title={t('xmailPim.cal.noEventsInPeriod')}
                    description={t('xmailPim.cal.noEventsDescription')}
                    action={
                      writableCalendars.length > 0 ? (
                        <Button
                          variant="primary"
                          size="sm"
                          leadingIcon={<Plus className="size-4" />}
                          onClick={() => openCreateEvent()}
                        >
                          {t('xmailPim.cal.newEvent')}
                        </Button>
                      ) : undefined
                    }
                  />
                ) : (
                  <div className="space-y-6">
                    {agendaDays.map((group) => (
                      <section key={group.day} className="space-y-2">
                        <div className="flex items-center gap-2 pb-1 border-b border-line">
                          <h3 className="text-[14px] leading-[22px] font-semibold text-text tabular-nums">
                            <Bdi>{formatDayMonthYear(dateFromDayNumber(group.day), locale)}</Bdi>
                          </h3>
                          {group.day === todayDay && (
                            <StatusBadge tone="info" label={t('xmailPim.cal.today')} />
                          )}
                        </div>
                        <div className="space-y-2">
                          {group.items.map((occ) => {
                            const preset = resolveCalendarColorPreset(occ.calendar.color)
                            return (
                              <button
                                key={occ.key}
                                type="button"
                                onClick={() => openEditEvent(occ)}
                                className="w-full text-start rounded-card border border-line bg-surface hover:bg-subtle p-3 flex flex-wrap items-start justify-between gap-3 cursor-pointer transition-colors"
                              >
                                <div className="flex items-start gap-3 min-w-0 flex-1">
                                  <span className={`mt-1.5 size-2.5 rounded-pill shrink-0 ${preset.dotClass}`} aria-hidden="true" />
                                  <div className="min-w-0 flex-1 space-y-1">
                                    <div className="flex flex-wrap items-center gap-2">
                                      <span className="text-[14px] leading-[22px] font-semibold text-text">
                                        {occ.event.summary}
                                      </span>
                                      <span className={`ds-badge ${preset.badgeClass}`}>
                                        {occ.calendar.name}
                                      </span>
                                    </div>
                                    <div className="flex flex-wrap items-center gap-3 text-[13px] leading-[20px] text-text-2">
                                      <Bdi className="font-mono tabular-nums">{formatOccurrenceTime(occ)}</Bdi>
                                      {occ.event.location && (
                                        <span className="inline-flex items-center gap-1">
                                          <MapPin className="size-3.5 text-muted" aria-hidden="true" />
                                          <span>{occ.event.location}</span>
                                        </span>
                                      )}
                                      {occ.parsed.recurrence !== 'none' && (
                                        <span className="inline-flex items-center gap-1 text-muted">
                                          <Repeat className="size-3.5" aria-hidden="true" />
                                          <span>{recurrenceLabel(occ.parsed.recurrence)}</span>
                                        </span>
                                      )}
                                      {occ.parsed.attendees.length > 0 && (
                                        <span className="inline-flex items-center gap-1 text-muted tabular-nums">
                                          <Users className="size-3.5" aria-hidden="true" />
                                          <span>{t('xmailPim.cal.attendeesBadge', { count: formatNumber(occ.parsed.attendees.length, locale) })}</span>
                                        </span>
                                      )}
                                      {occ.parsed.reminder !== 'none' && (
                                        <span className="inline-flex items-center gap-1 text-muted">
                                          <Bell className="size-3.5" aria-hidden="true" />
                                          <span>{reminderLabel(occ.parsed.reminder)}</span>
                                        </span>
                                      )}
                                    </div>
                                  </div>
                                </div>
                              </button>
                            )
                          })}
                        </div>
                      </section>
                    ))}
                  </div>
                )}
              </div>
            )}
          </div>

          {/* Selected day details panel under Month grid (also powers mobile Month view) */}
          {viewMode === 'month' && (
            <Card>
              <div className="flex flex-wrap items-center justify-between gap-3 pb-3 border-b border-line">
                <div className="flex items-center gap-2">
                  <span className="text-[14px] leading-[22px] font-semibold text-text">
                    {t('xmailPim.cal.selectedDay')}:
                  </span>
                  <Bdi className="text-[14px] leading-[22px] font-semibold text-accent tabular-nums">
                    {formatDayMonthYear(dateFromDayNumber(selectedDay), locale)}
                  </Bdi>
                </div>
                {writableCalendars.length > 0 && (
                  <Button
                    variant="secondary"
                    size="sm"
                    leadingIcon={<Plus className="size-4" />}
                    onClick={() => openCreateEvent(selectedDay)}
                  >
                    {t('xmailPim.cal.newEvent')}
                  </Button>
                )}
              </div>

              <div className="pt-3">
                {selectedDayEvents.length === 0 ? (
                  <p className="text-[13px] leading-[20px] text-muted">
                    {t('xmailPim.cal.noEventsOnDay', { date: formatDayMonthYear(dateFromDayNumber(selectedDay), locale) })}
                  </p>
                ) : (
                  <div className="space-y-2">
                    {selectedDayEvents.map((occ) => {
                      const preset = resolveCalendarColorPreset(occ.calendar.color)
                      return (
                        <button
                          key={occ.key}
                          type="button"
                          onClick={() => openEditEvent(occ)}
                          className="w-full text-start rounded-control border border-line bg-surface hover:bg-subtle p-3 flex flex-wrap items-center justify-between gap-2 cursor-pointer"
                        >
                          <div className="flex items-center gap-2.5 min-w-0">
                            <span className={`size-2.5 rounded-pill shrink-0 ${preset.dotClass}`} aria-hidden="true" />
                            <span className="text-[14px] leading-[22px] font-medium text-text truncate">
                              {occ.event.summary}
                            </span>
                            <span className={`ds-badge ${preset.badgeClass}`}>{occ.calendar.name}</span>
                          </div>
                          <Bdi className="text-[13px] leading-[20px] font-mono text-text-2 tabular-nums">
                            {formatOccurrenceTime(occ)}
                          </Bdi>
                        </button>
                      )
                    })}
                  </div>
                )}
              </div>
            </Card>
          )}
        </div>
      )}

      <EventDrawer
        open={drawerOpen}
        onOpenChange={setDrawerOpen}
        calendars={calendars}
        initialCalendarId={calendarFilter !== '__all__' ? calendarFilter : null}
        initialDate={drawerDate}
        editingEvent={editingEvent}
        onSaved={handleCalendarSaved}
        onConflict={() => {
          void loadWorkspace()
        }}
      />

      <Dialog
        open={importOpen}
        onOpenChange={(next) => {
          if (!importing) setImportOpen(next)
        }}
        title={t('xmailPim.cal.importIcsTitle')}
        description={t('xmailPim.cal.importIcsDesc')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setImportOpen(false)} disabled={importing}>
              {t('common.cancel')}
            </Button>
            <Button
              variant="primary"
              loading={importing}
              disabled={importing || !importTargetId}
              onClick={() => {
                void handleImportSubmit()
              }}
            >
              {t('xmailPim.pim.import')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          {importError && <ErrorState message={importError} />}

          <Field label={t('xmailPim.cal.targetCalendar')} required>
            {({ id }) => (
              <Select
                id={id}
                value={importTargetId}
                onValueChange={setImportTargetId}
                options={writableCalendars.map(c => ({ value: c.id, label: c.name }))}
                disabled={importing}
              />
            )}
          </Field>

          <Field label={t('xmailPim.cal.icsFileLabel')}>
            {({ id }) => (
              <input
                id={id}
                type="file"
                accept=".ics,text/calendar"
                disabled={importing}
                onChange={(e) => {
                  const file = e.target.files?.[0]
                  if (!file) return
                  void file.text().then(text => setImportIcsText(text))
                }}
                className="ds-input"
              />
            )}
          </Field>

          <Field label={t('xmailPim.cal.icsContentLabel')} required>
            {({ id }) => (
              <textarea
                id={id}
                rows={6}
                dir="ltr"
                value={importIcsText}
                onChange={(e) => setImportIcsText(e.target.value)}
                placeholder={t('xmailPim.cal.icsPlaceholder')}
                disabled={importing}
                className="ds-input font-mono min-h-[140px] py-2 resize-y"
              />
            )}
          </Field>
        </div>
      </Dialog>
    </div>
  )
}
