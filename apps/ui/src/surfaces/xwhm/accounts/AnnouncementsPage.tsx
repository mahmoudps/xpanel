import { Archive, Mail, Pencil, Plus, RefreshCw, Trash2 } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import {
  ActionMenu,
  Bdi,
  Button,
  ConfirmDialog,
  DataTable,
  Dialog,
  ErrorState,
  Field,
  Input,
  LiveReadState,
  PageHeader,
  Select,
  StatusBadge,
  Switch,
  TableSkeleton,
  useForm,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { isEmail, isUsername } from '../../../lib/form-rules.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import {
  buildBreadcrumbs,
  extractErrorMessage,
  type WorkspacePageProps,
} from './shared.tsx'
import './messages.ts'

type AnnouncementSeverity = 'info' | 'warning' | 'maintenance'
type AnnouncementPhase = 'scheduled' | 'live' | 'ended' | 'archived'
type AnnouncementAudience =
  | { readonly kind: 'all' }
  | { readonly kind: 'plan'; readonly planId: string }
  | { readonly kind: 'reseller'; readonly resellerId: string }
  | { readonly kind: 'accounts'; readonly usernames: readonly string[] }

interface AnnouncementRecord {
  readonly id: string
  readonly status: 'active' | 'archived'
  readonly phase: AnnouncementPhase
  readonly severity: AnnouncementSeverity
  readonly title: { readonly en: string; readonly ar: string }
  readonly body: { readonly en: string; readonly ar: string }
  readonly audience: AnnouncementAudience
  readonly startsAt: string | null
  readonly endsAt: string | null
  readonly createdAt: string
  readonly createdBy: string
  readonly updatedAt: string
  readonly updatedBy: string
}

interface AnnouncementsView {
  readonly state: 'default' | 'saved' | 'invalid'
  readonly revision: string
  readonly announcements: readonly AnnouncementRecord[]
  readonly choices: {
    readonly plans: readonly { readonly id: string; readonly name: string }[]
    readonly resellers: readonly { readonly id: string; readonly username: string }[]
  }
}

interface EmailReviewResponse {
  readonly review?: string
  readonly recipients?: number
  readonly sample?: readonly { readonly username: string; readonly address: string }[]
  readonly skipped?: readonly string[]
  readonly sent?: readonly { readonly username: string; readonly address: string }[]
  readonly failed?: readonly { readonly username: string; readonly error: string }[]
}

function toDatetimeLocalValue(iso: string | null): string {
  if (!iso) return ''
  const d = new Date(iso)
  if (Number.isNaN(d.getTime())) return ''
  const pad = (n: number) => String(n).padStart(2, '0')
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`
}

function fromDatetimeLocalValue(val: string): string | null {
  const trimmed = val.trim()
  if (!trimmed) return null
  const ms = Date.parse(trimmed)
  if (!Number.isFinite(ms)) return null
  return new Date(ms).toISOString()
}

export default function AnnouncementsPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const { pushToast } = useToast()

  const { data: view, loading, error: loadError, reload: load, apply } = useLiveResource(
    (signal) => apiGet<AnnouncementsView>('/api/server/announcements', { signal }),
  )
  const error = useMemo(() => (loadError ? extractErrorMessage(loadError, locale) : null), [loadError, locale])
  const [phaseFilter, setPhaseFilter] = useState<string>('all')

  const [editorOpen, setEditorOpen] = useState(false)
  const [editingId, setEditingId] = useState<string | null>(null)
  // The revision the open editor's values were based on, so a concurrent change is refused, not overwritten.
  const [editorRevision, setEditorRevision] = useState('')
  const [titleEn, setTitleEn] = useState('')
  const [titleAr, setTitleAr] = useState('')
  const [bodyEn, setBodyEn] = useState('')
  const [bodyAr, setBodyAr] = useState('')
  const [severity, setSeverity] = useState<AnnouncementSeverity>('info')
  const [audienceKind, setAudienceKind] = useState<'all' | 'plan' | 'reseller' | 'accounts'>('all')
  const [audiencePlanId, setAudiencePlanId] = useState('')
  const [audienceResellerId, setAudienceResellerId] = useState('')
  const [audienceUsernames, setAudienceUsernames] = useState('')
  const [startsAtInput, setStartsAtInput] = useState('')
  const [endsAtInput, setEndsAtInput] = useState('')
  const [saving, setSaving] = useState(false)

  const [archiveTarget, setArchiveTarget] = useState<AnnouncementRecord | null>(null)
  const [deleteTarget, setDeleteTarget] = useState<AnnouncementRecord | null>(null)

  const [emailOpen, setEmailOpen] = useState(false)
  const [fromName, setFromName] = useState('')
  const [fromAddress, setFromAddress] = useState('')
  const [emailSubject, setEmailSubject] = useState('')
  const [emailBody, setEmailBody] = useState('')
  const [includeResellerCustomers, setIncludeResellerCustomers] = useState(false)
  const [emailReview, setEmailReview] = useState<EmailReviewResponse | null>(null)
  const [emailPending, setEmailPending] = useState(false)
  const emailForm = useForm()

  const openCreate = () => {
    setEditingId(null)
    setEditorRevision(view?.revision ?? '')
    setTitleEn('')
    setTitleAr('')
    setBodyEn('')
    setBodyAr('')
    setSeverity('info')
    setAudienceKind('all')
    setAudiencePlanId(view?.choices.plans[0]?.id ?? '')
    setAudienceResellerId(view?.choices.resellers[0]?.id ?? '')
    setAudienceUsernames('')
    setStartsAtInput('')
    setEndsAtInput('')
    setEditorOpen(true)
  }

  const openEdit = useCallback((record: AnnouncementRecord) => {
    setEditingId(record.id)
    setEditorRevision(view?.revision ?? '')
    setTitleEn(record.title.en)
    setTitleAr(record.title.ar)
    setBodyEn(record.body.en)
    setBodyAr(record.body.ar)
    setSeverity(record.severity)
    setAudienceKind(record.audience.kind)
    setAudiencePlanId(record.audience.kind === 'plan' ? record.audience.planId : (view?.choices.plans[0]?.id ?? ''))
    setAudienceResellerId(record.audience.kind === 'reseller' ? record.audience.resellerId : (view?.choices.resellers[0]?.id ?? ''))
    setAudienceUsernames(record.audience.kind === 'accounts' ? record.audience.usernames.join(', ') : '')
    setStartsAtInput(toDatetimeLocalValue(record.startsAt))
    setEndsAtInput(toDatetimeLocalValue(record.endsAt))
    setEditorOpen(true)
  }, [view])

  const namedAccounts = audienceUsernames.split(/[\s,]+/).map(name => name.toLowerCase()).filter(Boolean)
  const plainText = (value: string) => (/[<>]/.test(value) ? t('forms.plainText') : null)
  const endsProblem = () => {
    const ends = Date.parse(endsAtInput)
    if (ends <= Date.parse(startsAtInput)) return translate(locale, 'xwhmAccounts.announcements.endAfterStart')
    return ends <= Date.now() ? translate(locale, 'xwhmAccounts.announcements.endInFuture') : null
  }

  const handleSave = async () => {
    if (!view || saving) return
    const audience: AnnouncementAudience = audienceKind === 'all'
      ? { kind: 'all' }
      : audienceKind === 'plan'
        ? { kind: 'plan', planId: audiencePlanId }
        : audienceKind === 'reseller'
          ? { kind: 'reseller', resellerId: audienceResellerId }
          : { kind: 'accounts', usernames: namedAccounts }

    const payload = {
      title: { en: titleEn.trim(), ar: titleAr.trim() },
      body: { en: bodyEn.trim(), ar: bodyAr.trim() },
      severity,
      audience,
      startsAt: fromDatetimeLocalValue(startsAtInput),
      endsAt: fromDatetimeLocalValue(endsAtInput),
      expectedRevision: editorRevision,
    }

    setSaving(true)
    try {
      const next = editingId
        ? await apiPut<AnnouncementsView>(`/api/server/announcements/${editingId}`, payload)
        : await apiPost<AnnouncementsView>('/api/server/announcements', payload)
      apply(() => next)
      setEditorOpen(false)
      pushToast({
        title: editingId
          ? translate(locale, 'xwhmAccounts.announcements.announcementUpdated')
          : translate(locale, 'xwhmAccounts.announcements.announcementPublished'),
        tone: 'ok',
      })
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: translate(locale, 'xwhmAccounts.announcements.couldNotSaveAnnouncement'),
        description: info.message,
        tone: info.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setSaving(false)
    }
  }

  const handleReviewEmail = async () => {
    if (emailPending || !emailForm.check()) return
    setEmailPending(true)
    try {
      const res = await apiPost<EmailReviewResponse>('/api/server/announcements/email', {
        fromName: fromName.trim(),
        fromAddress: fromAddress.trim(),
        subject: emailSubject.trim(),
        body: emailBody,
        includeResellerCustomers,
      })
      setEmailReview(res)
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: translate(locale, 'xwhmAccounts.announcements.reviewFailed'),
        description: info.message,
        tone: 'bad',
      })
    } finally {
      setEmailPending(false)
    }
  }

  const handleSendEmail = async () => {
    if (emailPending || !emailReview?.review) return
    setEmailPending(true)
    try {
      const res = await apiPost<EmailReviewResponse>('/api/server/announcements/email', {
        fromName: fromName.trim(),
        fromAddress: fromAddress.trim(),
        subject: emailSubject.trim(),
        body: emailBody,
        includeResellerCustomers,
        confirm: emailReview.review,
      })
      pushToast({
        title: translate(locale, 'xwhmAccounts.announcements.emailsSent'),
        description: translate(locale, 'xwhmAccounts.announcements.sentSentcountFailedFailedcount', { sentCount: formatNumber(res.sent?.length ?? 0, locale), failedCount: formatNumber(res.failed?.length ?? 0, locale) }),
        tone: (res.failed?.length ?? 0) > 0 ? 'warn' : 'ok',
      })
      setEmailOpen(false)
      setEmailReview(null)
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: translate(locale, 'xwhmAccounts.announcements.emailDeliveryFailed'),
        description: info.message,
        tone: info.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setEmailPending(false)
    }
  }

  const filtered = useMemo(() => {
    const items = view?.announcements ?? []
    if (phaseFilter === 'all') return items
    return items.filter(a => a.phase === phaseFilter)
  }, [view, phaseFilter])

  const columns = useMemo<DataTableColumn<AnnouncementRecord>[]>(() => [
    {
      id: 'title',
      header: translate(locale, 'xwhmAccounts.announcements.announcement'),
      sortValue: r => (locale === 'ar' ? r.title.ar : r.title.en),
      mobileRole: 'primary',
      cell: r => (
        <div className="min-w-0">
          <div className="font-semibold text-text">{locale === 'ar' ? r.title.ar : r.title.en}</div>
          <div className="text-[12px] leading-[18px] text-muted truncate max-w-md">
            {locale === 'ar' ? r.body.ar : r.body.en}
          </div>
        </div>
      ),
    },
    {
      id: 'severity',
      header: translate(locale, 'xwhmAccounts.announcements.severity'),
      sortValue: r => r.severity,
      mobileRole: 'secondary',
      cell: r => (
        <StatusBadge
          tone={r.severity === 'maintenance' ? 'bad' : r.severity === 'warning' ? 'warn' : 'info'}
          label={
            r.severity === 'maintenance'
              ? translate(locale, 'xwhmAccounts.announcements.maintenance')
              : r.severity === 'warning'
                ? translate(locale, 'xwhmAccounts.announcements.warning')
                : translate(locale, 'xwhmAccounts.announcements.info')
          }
        />
      ),
    },
    {
      id: 'audience',
      header: translate(locale, 'xwhmAccounts.announcements.audience'),
      cell: r => {
        if (r.audience.kind === 'all') return translate(locale, 'xwhmAccounts.common.allAccounts')
        if (r.audience.kind === 'plan') {
          const name = view?.choices.plans.find(p => p.id === (r.audience as { planId: string }).planId)?.name
          return translate(locale, 'xwhmAccounts.announcements.planName', { name: name ?? '—' })
        }
        if (r.audience.kind === 'reseller') {
          const name = view?.choices.resellers.find(res => res.id === (r.audience as { resellerId: string }).resellerId)?.username
          return translate(locale, 'xwhmAccounts.announcements.resellerName', { name: name ?? '—' })
        }
        return translate(locale, 'xwhmAccounts.announcements.usernamescountAccounts', { usernamesCount: formatNumber(r.audience.usernames.length, locale) })
      },
    },
    {
      id: 'phase',
      header: t('common.status'),
      sortValue: r => r.phase,
      mobileRole: 'metric',
      cell: r => (
        <StatusBadge
          tone={r.phase === 'live' ? 'ok' : r.phase === 'scheduled' ? 'info' : 'neutral'}
          label={
            r.phase === 'live'
              ? translate(locale, 'xwhmAccounts.announcements.live')
              : r.phase === 'scheduled'
                ? translate(locale, 'xwhmAccounts.announcements.scheduled')
                : r.phase === 'ended'
                  ? translate(locale, 'xwhmAccounts.announcements.ended')
                  : translate(locale, 'xwhmAccounts.announcements.archived')
          }
        />
      ),
    },
    {
      id: 'updated',
      header: translate(locale, 'xwhmAccounts.common.updated'),
      sortValue: r => r.updatedAt,
      cell: r => (
        <span className="text-[12px] leading-[18px] text-muted" data-ds-ts="true">
          <Bdi>{formatDateTime(r.updatedAt, locale)}</Bdi>
        </span>
      ),
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <ActionMenu
          items={[
            ...(r.status !== 'archived'
              ? [
                  {
                    id: 'edit',
                    label: t('common.edit'),
                    icon: <Pencil className="size-4" />,
                    onSelect: () => openEdit(r),
                  },
                  {
                    id: 'archive',
                    label: translate(locale, 'xwhmAccounts.announcements.archive'),
                    icon: <Archive className="size-4" />,
                    onSelect: () => setArchiveTarget(r),
                  },
                ]
              : []),
            {
              id: 'delete',
              label: t('common.delete'),
              icon: <Trash2 className="size-4" />,
              destructive: true,
              onSelect: () => setDeleteTarget(r),
            },
          ]}
        />
      ),
    },
  ], [locale, t, view, openEdit])

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route)}
        statusPill={<LiveReadState state={view?.state === 'invalid' ? 'host-gated' : (page.disposition ?? 'verified')} />}
        primaryAction={{
          label: translate(locale, 'xwhmAccounts.announcements.sendAnnouncement'),
          icon: <Plus className="size-4" />,
          onClick: openCreate,
        }}
        secondaryActions={[
          {
            id: 'email-users',
            label: translate(locale, 'xwhmAccounts.announcements.emailAllUsers'),
            icon: <Mail className="size-4" />,
            onSelect: () => {
              setEmailReview(null)
              setEmailOpen(true)
            },
          },
        ]}
      />

      {error && <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void load()} />}

      {loading ? (
        <TableSkeleton rows={5} columns={5} />
      ) : (
        <DataTable
          rows={filtered}
          columns={columns}
          getRowId={r => r.id}
          getRowLabel={r => (locale === 'ar' ? r.title.ar : r.title.en)}
          searchable
          searchPlaceholder={translate(locale, 'xwhmAccounts.announcements.searchAnnouncements')}
          searchMatcher={(r, q) =>
            r.title.en.toLowerCase().includes(q)
            || r.title.ar.toLowerCase().includes(q)
            || r.body.en.toLowerCase().includes(q)
            || r.body.ar.toLowerCase().includes(q)}
          toolbarExtra={
            <div className="flex flex-wrap items-center gap-2">
              <div className="w-40">
                <Select
                  ariaLabel={t('common.status')}
                  value={phaseFilter}
                  onValueChange={setPhaseFilter}
                  options={[
                    { value: 'all', label: translate(locale, 'xwhmAccounts.announcements.allPhases') },
                    { value: 'live', label: translate(locale, 'xwhmAccounts.announcements.live') },
                    { value: 'scheduled', label: translate(locale, 'xwhmAccounts.announcements.scheduled') },
                    { value: 'ended', label: translate(locale, 'xwhmAccounts.announcements.ended') },
                    { value: 'archived', label: translate(locale, 'xwhmAccounts.announcements.archived') },
                  ]}
                />
              </div>
              <Button variant="secondary" size="sm" leadingIcon={<RefreshCw className="size-4" />} onClick={() => void load()}>
                {t('common.refresh')}
              </Button>
            </div>
          }
          emptyTitle={translate(locale, 'xwhmAccounts.announcements.noAnnouncementsYet')}
          emptyDescription={translate(locale, 'xwhmAccounts.announcements.publishBilingualAnnouncementsAccountOwners')}
          emptyAction={
            <Button variant="primary" size="sm" onClick={openCreate}>
              {translate(locale, 'xwhmAccounts.announcements.sendAnnouncement')}
            </Button>
          }
        />
      )}

      <Dialog
        open={editorOpen}
        onOpenChange={(open) => { if (!open && !saving) setEditorOpen(false) }}
        title={editingId ? translate(locale, 'xwhmAccounts.announcements.editAnnouncement') : translate(locale, 'xwhmAccounts.announcements.newAnnouncement')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setEditorOpen(false)} disabled={saving}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={saving} onClick={() => void handleSave()}>
              {t('common.save')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={translate(locale, 'xwhmAccounts.announcements.titleEnglish')} required problem={plainText(titleEn)}>
              {({ id }) => (
                <Input id={id} dir="ltr" maxLength={140} value={titleEn} onChange={e => setTitleEn(e.target.value)} />
              )}
            </Field>
            <Field label={translate(locale, 'xwhmAccounts.announcements.titleArabic')} required problem={plainText(titleAr)}>
              {({ id }) => (
                <Input id={id} dir="rtl" maxLength={140} value={titleAr} onChange={e => setTitleAr(e.target.value)} />
              )}
            </Field>
          </div>
          <Field label={translate(locale, 'xwhmAccounts.announcements.messageEnglish')} required problem={plainText(bodyEn)}>
            {({ id }) => (
              <textarea
                id={id}
                dir="ltr"
                rows={3}
                maxLength={2000}
                value={bodyEn}
                onChange={e => setBodyEn(e.target.value)}
                className="ds-input"
              />
            )}
          </Field>
          <Field label={translate(locale, 'xwhmAccounts.announcements.messageArabic')} required problem={plainText(bodyAr)}>
            {({ id }) => (
              <textarea
                id={id}
                dir="rtl"
                rows={3}
                maxLength={2000}
                value={bodyAr}
                onChange={e => setBodyAr(e.target.value)}
                className="ds-input"
              />
            )}
          </Field>
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={translate(locale, 'xwhmAccounts.announcements.severity')}>
              {({ id }) => (
                <Select
                  id={id}
                  value={severity}
                  onValueChange={v => setSeverity(v as AnnouncementSeverity)}
                  options={[
                    { value: 'info', label: translate(locale, 'xwhmAccounts.announcements.info') },
                    { value: 'warning', label: translate(locale, 'xwhmAccounts.announcements.warning') },
                    { value: 'maintenance', label: translate(locale, 'xwhmAccounts.announcements.maintenance') },
                  ]}
                />
              )}
            </Field>
            <Field label={translate(locale, 'xwhmAccounts.announcements.audience')}>
              {({ id }) => (
                <Select
                  id={id}
                  value={audienceKind}
                  onValueChange={v => setAudienceKind(v as typeof audienceKind)}
                  options={[
                    { value: 'all', label: translate(locale, 'xwhmAccounts.common.allAccounts') },
                    { value: 'plan', label: translate(locale, 'xwhmAccounts.announcements.specificPlan'), disabled: !view?.choices.plans.length },
                    { value: 'reseller', label: translate(locale, 'xwhmAccounts.announcements.specificReseller'), disabled: !view?.choices.resellers.length },
                    { value: 'accounts', label: translate(locale, 'xwhmAccounts.announcements.selectedUsernames') },
                  ]}
                />
              )}
            </Field>
          </div>
          {audienceKind === 'plan' && (
            <Field label={translate(locale, 'xwhmAccounts.announcements.targetPlan')} required>
              {({ id }) => (
                <Select
                  id={id}
                  value={audiencePlanId}
                  onValueChange={setAudiencePlanId}
                  options={(view?.choices.plans ?? []).map(p => ({ value: p.id, label: p.name }))}
                />
              )}
            </Field>
          )}
          {audienceKind === 'reseller' && (
            <Field label={translate(locale, 'xwhmAccounts.announcements.targetReseller')} required>
              {({ id }) => (
                <Select
                  id={id}
                  value={audienceResellerId}
                  onValueChange={setAudienceResellerId}
                  options={(view?.choices.resellers ?? []).map(r => ({ value: r.id, label: r.username }))}
                />
              )}
            </Field>
          )}
          {audienceKind === 'accounts' && (
            <Field
              label={translate(locale, 'xwhmAccounts.announcements.accountUsernamesCommaseparated')}
              required
              problem={namedAccounts.length && namedAccounts.every(isUsername) ? null : translate(locale, 'xwhmAccounts.announcements.accountUsernamesRule')}
            >
              {({ id }) => (
                <Input
                  id={id}
                  technicalLtr
                  value={audienceUsernames}
                  onChange={e => setAudienceUsernames(e.target.value)}
                  placeholder="alpha, beta"
                />
              )}
            </Field>
          )}
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={translate(locale, 'xwhmAccounts.announcements.startsOptional')}>
              {({ id }) => (
                <Input id={id} type="datetime-local" technicalLtr value={startsAtInput} onChange={e => setStartsAtInput(e.target.value)} />
              )}
            </Field>
            <Field label={translate(locale, 'xwhmAccounts.announcements.endsOptional')} problem={endsProblem()}>
              {({ id }) => (
                <Input id={id} type="datetime-local" technicalLtr value={endsAtInput} onChange={e => setEndsAtInput(e.target.value)} />
              )}
            </Field>
          </div>
        </div>
      </Dialog>

      <ConfirmDialog
        reversible={false}
        open={archiveTarget !== null}
        onOpenChange={(open) => { if (!open) setArchiveTarget(null) }}
        title={translate(locale, 'xwhmAccounts.announcements.archiveAnnouncement')}
        description={translate(locale, 'xwhmAccounts.announcements.accountOwnersNoLongerSee')}
        targetLabel={archiveTarget ? (locale === 'ar' ? archiveTarget.title.ar : archiveTarget.title.en) : ''}
        destructive
        confirmLabel={translate(locale, 'xwhmAccounts.announcements.archive')}
        onConfirm={async () => {
          if (!archiveTarget || !view) return
          const next = await apiPost<AnnouncementsView>(`/api/server/announcements/${archiveTarget.id}/archive`, {
            expectedRevision: view.revision,
          })
          apply(() => next)
          pushToast({ title: translate(locale, 'xwhmAccounts.announcements.announcementArchived'), tone: 'ok' })
        }}
      />

      <ConfirmDialog
        reversible={false}
        open={deleteTarget !== null}
        onOpenChange={(open) => { if (!open) setDeleteTarget(null) }}
        title={translate(locale, 'xwhmAccounts.announcements.deleteAnnouncement')}
        description={translate(locale, 'xwhmAccounts.announcements.announcementLeavesListAccounts')}
        targetLabel={deleteTarget ? (locale === 'ar' ? deleteTarget.title.ar : deleteTarget.title.en) : ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!deleteTarget || !view) return
          const next = await apiDelete<AnnouncementsView>(`/api/server/announcements/${deleteTarget.id}`, {
            expectedRevision: view.revision,
          })
          apply(() => next)
          pushToast({ title: translate(locale, 'xwhmAccounts.announcements.announcementDeleted'), tone: 'ok' })
        }}
      />

      <Dialog
        open={emailOpen}
        form={emailForm}
        onOpenChange={(open) => { if (!open && !emailPending) setEmailOpen(false) }}
        title={translate(locale, 'xwhmAccounts.announcements.emailAllUsers')}
        description={translate(locale, 'xwhmAccounts.announcements.reviewRecipientsBeforeSendingOne')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setEmailOpen(false)} disabled={emailPending}>
              {t('common.cancel')}
            </Button>
            <Button variant="secondary" loading={emailPending} onClick={() => void handleReviewEmail()}>
              {translate(locale, 'xwhmAccounts.announcements.reviewRecipients')}
            </Button>
            {emailReview?.review && (
              <Button variant="primary" loading={emailPending} onClick={() => void handleSendEmail()}>
                {translate(locale, 'xwhmAccounts.announcements.sendRecipients', { recipients: formatNumber(emailReview.recipients ?? 0, locale) })}
              </Button>
            )}
          </>
        }
      >
        <div className="ds-form">
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={translate(locale, 'xwhmAccounts.announcements.senderName')} required>
              {({ id }) => <Input id={id} value={fromName} onChange={e => { setFromName(e.target.value); setEmailReview(null) }} />}
            </Field>
            <Field label={translate(locale, 'xwhmAccounts.announcements.senderEmail')} required problem={isEmail(fromAddress.trim()) ? null : t('forms.email')}>
              {({ id }) => <Input id={id} type="email" technicalLtr value={fromAddress} onChange={e => { setFromAddress(e.target.value); setEmailReview(null) }} />}
            </Field>
          </div>
          <Field label={translate(locale, 'xwhmAccounts.common.subject')} required>
            {({ id }) => <Input id={id} value={emailSubject} onChange={e => { setEmailSubject(e.target.value); setEmailReview(null) }} />}
          </Field>
          <Field label={translate(locale, 'xwhmAccounts.common.message')} required>
            {({ id }) => (
              <textarea
                id={id}
                rows={4}
                maxLength={20000}
                value={emailBody}
                onChange={e => { setEmailBody(e.target.value); setEmailReview(null) }}
                className="ds-input"
              />
            )}
          </Field>
          <Switch
            checked={includeResellerCustomers}
            onCheckedChange={(v) => { setIncludeResellerCustomers(v); setEmailReview(null) }}
            label={translate(locale, 'xwhmAccounts.announcements.includeResellerCustomers')}
          />
          {emailReview?.review && (
            <div className="rounded-control border border-line bg-subtle p-3 text-[13px] leading-[20px]">
              {translate(locale, 'xwhmAccounts.announcements.readySendRecipientsAccountsSkippedcount', { recipients: formatNumber(emailReview.recipients ?? 0, locale), skippedCount: formatNumber(emailReview.skipped?.length ?? 0, locale) })}
            </div>
          )}
        </div>
      </Dialog>
    </div>
  )
}
