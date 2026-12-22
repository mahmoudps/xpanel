import { Trash2 } from 'lucide-react'
import { useEffect, useMemo, useRef, useState, type FormEvent } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { Select } from '../../../components/Select.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { ApiError } from '../../../lib/api-client.ts'
import {
  COMMON_TIMEZONES,
  composeEventDescription,
  createCalendarEvent,
  deleteCalendarEvent,
  eventToFormInputs,
  formInputsToIcalDates,
  parseEventNotes,
  updateCalendarEvent,
  type PimCalendar,
  type PimCalendarEvent,
  type RecurrenceRule,
  type ReminderLead,
} from './pim-api.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import './messages.ts'

export interface EventDrawerProps {
  readonly open: boolean
  readonly onOpenChange: (open: boolean) => void
  readonly calendars: readonly PimCalendar[]
  readonly initialCalendarId: string | null
  readonly initialDate: string
  readonly editingEvent: { readonly calendar: PimCalendar; readonly event: PimCalendarEvent } | null
  readonly onSaved: (updatedCalendar: PimCalendar) => void
  readonly onConflict: () => void
}

const EMAIL_RE = /^[^\s@/\\]+@[^\s@/\\]+$/

export function EventDrawer({
  open,
  onOpenChange,
  calendars,
  initialCalendarId,
  initialDate,
  editingEvent,
  onSaved,
  onConflict,
}: EventDrawerProps) {
  const { t } = useI18n()
  const { pushToast } = useToast()

  const writableCalendars = useMemo(() => calendars.filter(cal => cal.canWrite), [calendars])
  // The fields are seeded when the drawer opens; a live refetch of the calendars must not reset edits.
  const calendarsRef = useRef({ calendars, writableCalendars })
  calendarsRef.current = { calendars, writableCalendars }

  const [calendarId, setCalendarId] = useState('')
  const [summary, setSummary] = useState('')
  const [allDay, setAllDay] = useState(false)
  const [startDate, setStartDate] = useState(initialDate)
  const [startTime, setStartTime] = useState('09:00')
  const [endDate, setEndDate] = useState(initialDate)
  const [endTime, setEndTime] = useState('10:00')
  const [timezone, setTimezone] = useState('UTC')
  const [location, setLocation] = useState('')
  const [recurrence, setRecurrence] = useState<RecurrenceRule>('none')
  const [attendeesInput, setAttendeesInput] = useState('')
  const [reminder, setReminder] = useState<ReminderLead>('none')
  const [notes, setNotes] = useState('')

  const [saving, setSaving] = useState(false)
  const [confirmDeleteOpen, setConfirmDeleteOpen] = useState(false)
  const [formError, setFormError] = useState<{ readonly message: string; readonly unknownOutcome: boolean } | null>(null)
  const [fieldErrors, setFieldErrors] = useState<Readonly<Record<string, string>>>({})

  useEffect(() => {
    if (!open) return
    setFormError(null)
    setFieldErrors({})
    if (editingEvent) {
      const { calendar, event } = editingEvent
      const timing = eventToFormInputs(event)
      const parsed = parseEventNotes(event.description)
      setCalendarId(calendar.id)
      setSummary(event.summary)
      setAllDay(timing.allDay)
      setStartDate(timing.startDate)
      setStartTime(timing.startTime)
      setEndDate(timing.endDate)
      setEndTime(timing.endTime)
      setTimezone(event.timezone || calendar.timezone || 'UTC')
      setLocation(event.location)
      setRecurrence(parsed.recurrence)
      setAttendeesInput(parsed.attendees.join(', '))
      setReminder(parsed.reminder)
      setNotes(parsed.notes)
    } else {
      const { calendars, writableCalendars } = calendarsRef.current
      const preferred =
        writableCalendars.find(cal => cal.id === initialCalendarId) ??
        writableCalendars[0] ??
        calendars[0] ??
        null
      setCalendarId(preferred?.id ?? '')
      setSummary('')
      setAllDay(false)
      setStartDate(initialDate)
      setStartTime('09:00')
      setEndDate(initialDate)
      setEndTime('10:00')
      setTimezone(preferred?.timezone || 'UTC')
      setLocation('')
      setRecurrence('none')
      setAttendeesInput('')
      setReminder('none')
      setNotes('')
    }
  }, [open, editingEvent, initialCalendarId, initialDate])

  const selectedCalendar = useMemo(
    () => calendars.find(cal => cal.id === calendarId) ?? null,
    [calendars, calendarId],
  )
  const readOnly = Boolean(editingEvent && !editingEvent.calendar.canWrite) || (!editingEvent && !selectedCalendar?.canWrite)

  const timezoneOptions = useMemo(() => {
    const set = new Set(COMMON_TIMEZONES)
    if (timezone) set.add(timezone)
    return [...set].map(tz => ({ value: tz, label: tz }))
  }, [timezone])

  const calendarOptions = useMemo(() => {
    const source = editingEvent ? calendars : writableCalendars
    return source.map(cal => ({
      value: cal.id,
      label: cal.canManage ? cal.name : `${cal.name} (${cal.owner})`,
    }))
  }, [editingEvent, calendars, writableCalendars])

  const handleSubmit = async (e?: FormEvent) => {
    e?.preventDefault()
    if (saving || readOnly || !selectedCalendar) return

    const nextErrors: Record<string, string> = {}
    const cleanSummary = summary.trim()
    if (!cleanSummary) {
      nextErrors.summary = t('xmailPim.cal.errSummaryRequired')
    }

    const parsedDates = formInputsToIcalDates({
      allDay,
      startDate,
      startTime,
      endDate,
      endTime,
      timezone,
    })
    if (!parsedDates) {
      nextErrors.endDate = t('xmailPim.cal.errDatesInvalid')
    }

    const attendees = attendeesInput
      .split(',')
      .map(item => item.trim().toLowerCase())
      .filter(Boolean)
    if (attendees.some(addr => !EMAIL_RE.test(addr))) {
      nextErrors.attendees = t('xmailPim.cal.errAttendeesInvalid')
    }

    if (Object.keys(nextErrors).length > 0 || !parsedDates) {
      setFieldErrors(nextErrors)
      return
    }

    setFieldErrors({})
    setFormError(null)
    setSaving(true)

    const description = composeEventDescription({
      notes,
      recurrence,
      attendees,
      reminder,
    })

    try {
      const payload = {
        summary: cleanSummary,
        description,
        location: location.trim(),
        dtstart: parsedDates.dtstart,
        dtend: parsedDates.dtend,
        timezone,
        expectedRevision: editingEvent ? editingEvent.calendar.revision : selectedCalendar.revision,
      }
      const res = editingEvent
        ? await updateCalendarEvent(editingEvent.calendar.id, editingEvent.event.id, payload)
        : await createCalendarEvent(selectedCalendar.id, payload)

      pushToast({
        title: editingEvent ? t('xmailPim.cal.eventUpdated') : t('xmailPim.cal.eventCreated'),
        description: cleanSummary,
        tone: 'ok',
      })
      onSaved(res.calendar)
      onOpenChange(false)
    } catch (err) {
      if (err instanceof ApiError) {
        if (err.status === 409) {
          setFormError({ message: t('xmailPim.pim.conflictError'), unknownOutcome: false })
          onConflict()
        } else {
          setFormError({
            message: err.unknownOutcome ? t('xmailPim.pim.unknownOutcome') : err.message,
            unknownOutcome: err.unknownOutcome,
          })
        }
      } else {
        setFormError({ message: t('states.errorDefaultBody'), unknownOutcome: false })
      }
    } finally {
      setSaving(false)
    }
  }

  const handleDelete = async () => {
    if (!editingEvent || !editingEvent.calendar.canWrite) return
    const updatedCalendar = await deleteCalendarEvent(
      editingEvent.calendar.id,
      editingEvent.event.id,
      editingEvent.calendar.revision,
    )
    pushToast({
      title: t('xmailPim.cal.eventDeleted'),
      description: editingEvent.event.summary,
      tone: 'ok',
    })
    onSaved(updatedCalendar)
    onOpenChange(false)
  }

  return (
    <>
      <Drawer
        open={open}
        onOpenChange={(next) => {
          if (!saving) onOpenChange(next)
        }}
        title={editingEvent ? t('xmailPim.cal.editEvent') : t('xmailPim.cal.newEvent')}
        description={editingEvent ? t('xmailPim.cal.eventDrawerEditDesc') : t('xmailPim.cal.eventDrawerCreateDesc')}
        footer={
          <div className="flex w-full flex-wrap items-center justify-between gap-3">
            <div>
              {editingEvent && editingEvent.calendar.canWrite && (
                <Button
                  variant="danger"
                  size="sm"
                  leadingIcon={<Trash2 className="size-4" />}
                  onClick={() => setConfirmDeleteOpen(true)}
                  disabled={saving}
                >
                  {t('common.delete')}
                </Button>
              )}
            </div>
            <div className="flex items-center gap-3">
              <Button variant="secondary" onClick={() => onOpenChange(false)} disabled={saving}>
                {t('common.cancel')}
              </Button>
              {!readOnly && (
                <Button
                  variant="primary"
                  loading={saving}
                  disabled={saving || !selectedCalendar}
                  onClick={() => {
                    void handleSubmit()
                  }}
                >
                  {saving ? t('common.saving') : t('common.save')}
                </Button>
              )}
            </div>
          </div>
        }
      >
        <form
          className="ds-form"
          onSubmit={(e) => {
            void handleSubmit(e)
          }}
        >
          {readOnly && (
            <div className="rounded-control border border-warn-line bg-warn-soft p-3 flex items-center justify-between gap-2">
              <span className="text-[13px] leading-[20px] text-text">{t('xmailPim.cal.eventDrawerReadOnly')}</span>
              <StatusBadge tone="warn" label={t('xmailPim.pim.readOnly')} />
            </div>
          )}

          {formError && (
            <ErrorState
              message={formError.message}
              unknownOutcome={formError.unknownOutcome}
            />
          )}

          <Field label={t('xmailPim.cal.fieldCalendar')} required>
            {({ id, describedBy, invalid }) => (
              <Select
                id={id}
                value={calendarId}
                onValueChange={(nextId) => {
                  setCalendarId(nextId)
                  const nextCal = calendars.find(c => c.id === nextId)
                  if (nextCal && !editingEvent) setTimezone(nextCal.timezone)
                }}
                options={calendarOptions}
                ariaDescribedBy={describedBy}
                invalid={invalid}
                disabled={Boolean(editingEvent) || readOnly || saving}
              />
            )}
          </Field>

          <Field label={t('xmailPim.cal.fieldSummary')} required error={fieldErrors.summary}>
            {({ id, describedBy, invalid }) => (
              <Input
                id={id}
                value={summary}
                onChange={(e) => setSummary(e.target.value)}
                placeholder={t('xmailPim.cal.fieldSummaryPlaceholder')}
                aria-describedby={describedBy}
                aria-invalid={invalid || undefined}
                disabled={readOnly || saving}
                maxLength={300}
                autoFocus
              />
            )}
          </Field>

          <Switch
            label={t('xmailPim.cal.fieldAllDay')}
            checked={allDay}
            onCheckedChange={setAllDay}
            disabled={readOnly || saving}
          />

          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={t('xmailPim.cal.fieldStartDate')} required>
              {({ id, describedBy, invalid }) => (
                <Input
                  id={id}
                  type="date"
                  value={startDate}
                  onChange={(e) => {
                    const val = e.target.value
                    setStartDate(val)
                    if (endDate < val) setEndDate(val)
                  }}
                  aria-describedby={describedBy}
                  aria-invalid={invalid || undefined}
                  disabled={readOnly || saving}
                  technicalLtr
                  className="tabular-nums"
                />
              )}
            </Field>

            {!allDay && (
              <Field label={t('xmailPim.cal.fieldStartTime')} required>
                {({ id, describedBy, invalid }) => (
                  <Input
                    id={id}
                    type="time"
                    value={startTime}
                    onChange={(e) => setStartTime(e.target.value)}
                    aria-describedby={describedBy}
                    aria-invalid={invalid || undefined}
                    disabled={readOnly || saving}
                    technicalLtr
                    className="tabular-nums"
                  />
                )}
              </Field>
            )}

            <Field label={t('xmailPim.cal.fieldEndDate')} required error={fieldErrors.endDate}>
              {({ id, describedBy, invalid }) => (
                <Input
                  id={id}
                  type="date"
                  value={endDate}
                  onChange={(e) => setEndDate(e.target.value)}
                  aria-describedby={describedBy}
                  aria-invalid={invalid || undefined}
                  disabled={readOnly || saving}
                  technicalLtr
                  className="tabular-nums"
                />
              )}
            </Field>

            {!allDay && (
              <Field label={t('xmailPim.cal.fieldEndTime')} required>
                {({ id, describedBy, invalid }) => (
                  <Input
                    id={id}
                    type="time"
                    value={endTime}
                    onChange={(e) => setEndTime(e.target.value)}
                    aria-describedby={describedBy}
                    aria-invalid={invalid || undefined}
                    disabled={readOnly || saving}
                    technicalLtr
                    className="tabular-nums"
                  />
                )}
              </Field>
            )}
          </div>

          <Field label={t('xmailPim.cal.fieldTimezone')}>
            {({ id, describedBy, invalid }) => (
              <Select
                id={id}
                value={timezone}
                onValueChange={setTimezone}
                options={timezoneOptions}
                ariaDescribedBy={describedBy}
                invalid={invalid}
                disabled={readOnly || saving || allDay}
              />
            )}
          </Field>

          <Field label={t('xmailPim.cal.fieldLocation')}>
            {({ id, describedBy, invalid }) => (
              <Input
                id={id}
                value={location}
                onChange={(e) => setLocation(e.target.value)}
                placeholder={t('xmailPim.cal.fieldLocationPlaceholder')}
                aria-describedby={describedBy}
                aria-invalid={invalid || undefined}
                disabled={readOnly || saving}
                maxLength={500}
              />
            )}
          </Field>

          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={t('xmailPim.cal.fieldRecurrence')}>
              {({ id, describedBy, invalid }) => (
                <Select
                  id={id}
                  value={recurrence}
                  onValueChange={(val) => setRecurrence(val as RecurrenceRule)}
                  options={[
                    { value: 'none', label: t('xmailPim.cal.recurrenceNone') },
                    { value: 'daily', label: t('xmailPim.cal.recurrenceDaily') },
                    { value: 'weekly', label: t('xmailPim.cal.recurrenceWeekly') },
                    { value: 'monthly', label: t('xmailPim.cal.recurrenceMonthly') },
                    { value: 'yearly', label: t('xmailPim.cal.recurrenceYearly') },
                  ]}
                  ariaDescribedBy={describedBy}
                  invalid={invalid}
                  disabled={readOnly || saving}
                />
              )}
            </Field>

            <Field label={t('xmailPim.cal.fieldReminder')}>
              {({ id, describedBy, invalid }) => (
                <Select
                  id={id}
                  value={reminder}
                  onValueChange={(val) => setReminder(val as ReminderLead)}
                  options={[
                    { value: 'none', label: t('xmailPim.cal.reminderNone') },
                    { value: '5m', label: t('xmailPim.cal.reminder5m') },
                    { value: '15m', label: t('xmailPim.cal.reminder15m') },
                    { value: '30m', label: t('xmailPim.cal.reminder30m') },
                    { value: '1h', label: t('xmailPim.cal.reminder1h') },
                    { value: '1d', label: t('xmailPim.cal.reminder1d') },
                  ]}
                  ariaDescribedBy={describedBy}
                  invalid={invalid}
                  disabled={readOnly || saving}
                />
              )}
            </Field>
          </div>

          <Field
            label={t('xmailPim.cal.fieldAttendees')}
            hint={t('xmailPim.cal.fieldAttendeesHint')}
            error={fieldErrors.attendees}
          >
            {({ id, describedBy, invalid }) => (
              <Input
                id={id}
                value={attendeesInput}
                onChange={(e) => setAttendeesInput(e.target.value)}
                placeholder={t('xmailPim.cal.fieldAttendeesPlaceholder')}
                aria-describedby={describedBy}
                aria-invalid={invalid || undefined}
                disabled={readOnly || saving}
                technicalLtr
              />
            )}
          </Field>

          <Field label={t('xmailPim.cal.fieldDescription')}>
            {({ id, describedBy, invalid }) => (
              <textarea
                id={id}
                rows={3}
                value={notes}
                onChange={(e) => setNotes(e.target.value)}
                placeholder={t('xmailPim.cal.fieldDescriptionPlaceholder')}
                aria-describedby={describedBy}
                aria-invalid={invalid || undefined}
                disabled={readOnly || saving}
                maxLength={4000}
                className="ds-input min-h-[88px] py-2 resize-y"
              />
            )}
          </Field>

          {editingEvent && (
            <div className="pt-2 border-t border-line flex flex-wrap items-center justify-between gap-2 text-[12px] leading-[18px] text-muted">
              <span>{t('xmailPim.cal.fieldCalendar')}: {editingEvent.calendar.name}</span>
              <Bdi className="font-mono">{editingEvent.event.uid}</Bdi>
            </div>
          )}
        </form>
      </Drawer>

      {editingEvent && (
        <ConfirmDialog
          reversible={false}
          open={confirmDeleteOpen}
          onOpenChange={setConfirmDeleteOpen}
          title={t('xmailPim.cal.deleteEventTitle')}
          description={t('xmailPim.cal.deleteEventBody')}
          targetLabel={editingEvent.event.summary}
          confirmLabel={t('common.delete')}
          destructive
          onConfirm={handleDelete}
        />
      )}
    </>
  )
}
