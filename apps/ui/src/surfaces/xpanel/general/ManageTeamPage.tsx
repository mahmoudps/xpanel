import {
  Ban,
  Check,
  Copy,
  KeyRound,
  Pencil,
  Plus,
  RotateCcw,
  Trash2,
} from 'lucide-react'
import { useMemo, useState } from 'react'
import { ActionMenu } from '../../../components/ActionMenu.tsx'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Skeleton, TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { ApiError, apiDelete, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import { bi, buildBreadcrumbs, extractErrorMessage, type WorkspacePageProps } from './shared.tsx'
import { TeamActivity } from './TeamActivity.tsx'

type TeamRole = 'administrator' | 'database' | 'email' | 'web'

const TEAM_ROLE_DEFS: readonly {
  readonly id: TeamRole
  readonly en: string
  readonly ar: string
  readonly descEn: string
  readonly descAr: string
}[] = [
  {
    id: 'administrator',
    en: 'Administrator',
    ar: 'مدير',
    descEn: 'All account tools except calendars/contacts, service users, owner preferences, API tokens, and team management.',
    descAr: 'جميع أدوات الحساب باستثناء التقويم وجهات الاتصال ومستخدمي الخدمات وتفضيلات المالك والرموز وإدارة الفريق.',
  },
  {
    id: 'database',
    en: 'Database',
    ar: 'قواعد البيانات',
    descEn: 'MariaDB, PostgreSQL, remote access, and database tools.',
    descAr: 'أدوات MariaDB وPostgreSQL والوصول البعيد.',
  },
  {
    id: 'email',
    en: 'Email',
    ar: 'البريد الإلكتروني',
    descEn: 'Email accounts, forwarders, filters, deliverability, and quarantine.',
    descAr: 'حسابات البريد والمحولات والمرشحات وقابلية التسليم والحجر.',
  },
  {
    id: 'web',
    en: 'Web',
    ar: 'الويب والملفات',
    descEn: 'Files, domains, DNS, staging, and software tools.',
    descAr: 'الملفات والنطاقات وDNS ومواقع التجربة والبرمجيات.',
  },
]

interface TeamMemberRow {
  readonly id: string
  readonly username: string
  readonly roles: readonly TeamRole[]
  readonly contactEmail: string
  readonly notes: string
  readonly expiresAt: string | null
  readonly expiryReason: string | null
  readonly status: 'active' | 'suspended'
  readonly suspendReason: string | null
  readonly createdAt: string
  readonly updatedAt: string
  readonly phase: 'active' | 'suspended' | 'expired'
  readonly toolCount: number
  readonly signIn: {
    readonly password: 'set' | 'not-set'
    readonly linkExpiresAt: string | null
    readonly lastLoginAt: string | null
  }
}

interface TeamViewResponse {
  readonly state: 'default' | 'saved' | 'invalid'
  readonly revision: string
  readonly account: { readonly username: string; readonly primaryDomain: string }
  readonly limits: { readonly roleHolders: number; readonly members: number; readonly roleHoldersUsed: number }
  readonly members: readonly TeamMemberRow[]
  readonly signIn: { readonly available: boolean }
  readonly passwordLink?: { readonly path: string; readonly expiresAt: string }
}

function roleLabel(role: TeamRole, locale: LocaleCode): string {
  const def = TEAM_ROLE_DEFS.find(r => r.id === role)
  return def ? bi(locale, def.en, def.ar) : role
}

function toDatetimeLocalValue(iso: string | null): string {
  if (!iso) return ''
  const date = new Date(iso)
  if (Number.isNaN(date.getTime())) return ''
  const pad = (n: number) => String(n).padStart(2, '0')
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}T${pad(date.getHours())}:${pad(date.getMinutes())}`
}

export function ManageTeamPage({ surface, section, page }: WorkspacePageProps) {
  const { me } = useAuth()
  const { locale, t, tPage, tSection } = useI18n()
  const { pushToast } = useToast()

  const { data: team, loading, error: loadError, reload: loadTeam } = useLiveResource((signal) =>
    apiGet<TeamViewResponse>('/api/account/team', { signal }),
  )
  const error = loadError ? extractErrorMessage(loadError, locale) : null

  const [drawerOpen, setDrawerOpen] = useState(false)
  const [editingMember, setEditingMember] = useState<TeamMemberRow | null>(null)
  const [username, setUsername] = useState('')
  const [contactEmail, setContactEmail] = useState('')
  const [roles, setRoles] = useState<TeamRole[]>([])
  const [notes, setNotes] = useState('')
  const [expiresLocal, setExpiresLocal] = useState('')
  const [expiryReason, setExpiryReason] = useState('')
  const [formSaving, setFormSaving] = useState(false)
  const [formError, setFormError] = useState<string | null>(null)
  const [formRevision, setFormRevision] = useState('')

  const [suspendingMember, setSuspendingMember] = useState<TeamMemberRow | null>(null)
  const [suspendReason, setSuspendReason] = useState('')
  const [suspendPending, setSuspendPending] = useState(false)
  const [suspendError, setSuspendError] = useState<string | null>(null)
  const [suspendRevision, setSuspendRevision] = useState('')

  const [deletingMember, setDeletingMember] = useState<TeamMemberRow | null>(null)

  const [generatedLink, setGeneratedLink] = useState<{
    readonly username: string
    readonly url: string
    readonly expiresAt: string
  } | null>(null)
  const [copiedLink, setCopiedLink] = useState(false)

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)
  const breadcrumbs = useMemo(
    () => buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route),
    [surface, sectionTitle, pageTitle, page.route],
  )

  const openCreateDrawer = () => {
    setEditingMember(null)
    setUsername('')
    setContactEmail('')
    setRoles([])
    setNotes('')
    setExpiresLocal('')
    setExpiryReason('')
    setFormError(null)
    setFormRevision(team?.revision ?? '')
    setDrawerOpen(true)
  }

  const openEditDrawer = (member: TeamMemberRow) => {
    setEditingMember(member)
    setUsername(member.username)
    setContactEmail(member.contactEmail)
    setRoles([...member.roles])
    setNotes(member.notes)
    setExpiresLocal(toDatetimeLocalValue(member.expiresAt))
    setExpiryReason(member.expiryReason ?? '')
    setFormError(null)
    setFormRevision(team?.revision ?? '')
    setDrawerOpen(true)
  }

  const toggleRole = (role: TeamRole, checked: boolean) => {
    setRoles((prev) => {
      if (checked) return prev.includes(role) ? prev : [...prev, role]
      return prev.filter(item => item !== role)
    })
  }

  const handleSaveMember = async (event: React.FormEvent) => {
    event.preventDefault()
    if (!team || formSaving) return

    const emailVal = contactEmail.trim().toLowerCase()
    if (!emailVal) {
      setFormError(bi(locale, 'Contact email is required.', 'بريد التواصل مطلوب.'))
      return
    }
    if (!editingMember && !username.trim()) {
      setFormError(bi(locale, 'Username is required.', 'اسم المستخدم مطلوب.'))
      return
    }

    let expiresAtIso: string | null = null
    if (expiresLocal.trim()) {
      const parsed = new Date(expiresLocal.trim())
      if (Number.isNaN(parsed.getTime())) {
        setFormError(bi(locale, 'Invalid expiry date/time.', 'تاريخ أو وقت الانتهاء غير صالح.'))
        return
      }
      expiresAtIso = parsed.toISOString()
    }

    const reasonVal = expiresAtIso ? (expiryReason.trim() || null) : null

    setFormSaving(true)
    setFormError(null)
    try {
      if (editingMember) {
        await apiPut<TeamViewResponse>(`/api/account/team/${encodeURIComponent(editingMember.id)}`, {
          expectedRevision: formRevision,
          contactEmail: emailVal,
          roles,
          notes: notes.trim(),
          expiresAt: expiresAtIso,
          expiryReason: reasonVal,
        })
        await loadTeam()
        pushToast({
          title: bi(locale, 'Team member updated', 'تم تحديث عضو الفريق'),
          description: editingMember.username,
          tone: 'ok',
        })
      } else {
        await apiPost<TeamViewResponse>('/api/account/team', {
          expectedRevision: formRevision,
          username: username.trim().toLowerCase(),
          contactEmail: emailVal,
          roles,
          notes: notes.trim(),
          expiresAt: expiresAtIso,
          expiryReason: reasonVal,
        })
        await loadTeam()
        pushToast({
          title: bi(locale, 'Team member added', 'تمت إضافة عضو الفريق'),
          description: username.trim().toLowerCase(),
          tone: 'ok',
        })
      }
      setDrawerOpen(false)
    } catch (err) {
      const parsed = extractErrorMessage(err, locale)
      setFormError(parsed.message)
      if (parsed.unknownOutcome) {
        pushToast({
          title: t('states.unknownOutcomeTitle'),
          description: parsed.message,
          tone: 'warn',
        })
      }
    } finally {
      setFormSaving(false)
    }
  }

  const handleIssuePasswordLink = async (member: TeamMemberRow) => {
    if (!team) return
    try {
      const res = await apiPost<TeamViewResponse>(`/api/account/team/${encodeURIComponent(member.id)}/password-link`, {
        expectedRevision: team.revision,
      })
      await loadTeam()
      if (res.passwordLink) {
        const fullUrl = `${window.location.origin}${res.passwordLink.path}`
        setGeneratedLink({
          username: member.username,
          url: fullUrl,
          expiresAt: res.passwordLink.expiresAt,
        })
        setCopiedLink(false)
      }
      pushToast({
        title: bi(locale, 'Password link created', 'تم إنشاء رابط كلمة المرور'),
        description: member.username,
        tone: 'ok',
      })
    } catch (err) {
      const parsed = extractErrorMessage(err, locale)
      pushToast({
        title: bi(locale, 'Could not create password link', 'تعذر إنشاء رابط كلمة المرور'),
        description: parsed.message,
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
      })
    }
  }

  const handleSuspendConfirm = async (event: React.FormEvent) => {
    event.preventDefault()
    if (!team || !suspendingMember || suspendPending) return
    const reason = suspendReason.trim()
    if (!reason) {
      setSuspendError(bi(locale, 'Enter a reason for suspension.', 'أدخل سبب التعليق.'))
      return
    }
    setSuspendPending(true)
    setSuspendError(null)
    try {
      await apiPost<TeamViewResponse>(
        `/api/account/team/${encodeURIComponent(suspendingMember.id)}/suspend`,
        { expectedRevision: suspendRevision, reason },
      )
      await loadTeam()
      setSuspendingMember(null)
      setSuspendReason('')
      pushToast({
        title: bi(locale, 'Team member suspended', 'تم تعليق عضو الفريق'),
        description: suspendingMember.username,
        tone: 'ok',
      })
    } catch (err) {
      setSuspendError(extractErrorMessage(err, locale).message)
    } finally {
      setSuspendPending(false)
    }
  }

  const handleReinstate = async (member: TeamMemberRow) => {
    if (!team) return
    try {
      await apiPost<TeamViewResponse>(
        `/api/account/team/${encodeURIComponent(member.id)}/reinstate`,
        { expectedRevision: team.revision },
      )
      await loadTeam()
      pushToast({
        title: bi(locale, 'Team member reinstated', 'تمت إعادة تفعيل عضو الفريق'),
        description: member.username,
        tone: 'ok',
      })
    } catch (err) {
      const parsed = extractErrorMessage(err, locale)
      pushToast({
        title: bi(locale, 'Could not reinstate member', 'تعذر إعادة التفعيل'),
        description: parsed.message,
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
      })
    }
  }

  const handleDeleteMember = async () => {
    if (!team || !deletingMember) return
    await apiDelete<TeamViewResponse>(
      `/api/account/team/${encodeURIComponent(deletingMember.id)}`,
      {
        expectedRevision: team.revision,
        confirmUsername: deletingMember.username,
      },
    )
    await loadTeam()
    pushToast({
      title: bi(locale, 'Team member removed', 'تمت إزالة عضو الفريق'),
      description: deletingMember.username,
      tone: 'ok',
    })
  }

  const handleCopyLink = async () => {
    if (!generatedLink) return
    try {
      await navigator.clipboard.writeText(generatedLink.url)
      setCopiedLink(true)
      pushToast({ title: bi(locale, 'Link copied', 'تم نسخ الرابط'), tone: 'ok' })
    } catch {
      pushToast({ title: bi(locale, 'Copy from the field above', 'انسخ الرابط من الحقل أعلاه'), tone: 'info' })
    }
  }

  const stats = useMemo<StatItem[]>(() => {
    const members = team?.members ?? []
    const activeCount = members.filter(m => m.phase === 'active').length
    return [
      {
        id: 'members',
        label: bi(locale, 'Team members', 'أعضاء الفريق'),
        value: team ? formatNumber(members.length, locale) : '—',
        helper: team ? `${bi(locale, 'Limit', 'الحد')}: ${formatNumber(team.limits.members, locale)}` : undefined,
      },
      {
        id: 'role-holders',
        label: bi(locale, 'Role holders', 'حاملو الأدوار'),
        value: team ? `${formatNumber(team.limits.roleHoldersUsed, locale)} / ${formatNumber(team.limits.roleHolders, locale)}` : '—',
        helper: bi(locale, 'Max members holding roles', 'الحد الأقصى لحاملي الأدوار'),
      },
      {
        id: 'active',
        label: bi(locale, 'Active members', 'الأعضاء النشطون'),
        value: team ? formatNumber(activeCount, locale) : '—',
      },
      {
        id: 'signin',
        label: bi(locale, 'Team sign-in', 'تسجيل دخول الفريق'),
        value: team?.signIn.available ? t('common.enabled') : t('common.unavailable'),
        badge: team
          ? {
              tone: team.signIn.available ? 'ok' : 'warn',
              label: team.signIn.available ? t('states.verified') : t('states.unavailable'),
            }
          : undefined,
      },
    ]
  }, [locale, t, team])

  const columns = useMemo<DataTableColumn<TeamMemberRow>[]>(() => [
    {
      id: 'username',
      header: t('auth.usernameLabel'),
      sortValue: row => row.username,
      mobileRole: 'primary',
      cell: row => (
        <div className="min-w-0 space-y-0.5">
          <div className="font-mono text-[14px] leading-[22px] font-semibold text-text">
            <Bdi>{row.username}</Bdi>
          </div>
          <div className="font-mono text-[12px] leading-[18px] text-muted">
            <Bdi>{row.contactEmail}</Bdi>
          </div>
        </div>
      ),
    },
    {
      id: 'roles',
      header: bi(locale, 'Roles', 'الأدوار'),
      mobileRole: 'secondary',
      cell: row => (
        <div className="flex flex-wrap items-center gap-1.5">
          {row.roles.length === 0 ? (
            <StatusBadge tone="neutral" label={bi(locale, 'No tools', 'بدون أدوات')} />
          ) : (
            row.roles.map(role => (
              <StatusBadge key={role} tone="info" label={roleLabel(role, locale)} />
            ))
          )}
        </div>
      ),
    },
    {
      id: 'phase',
      header: t('common.status'),
      sortValue: row => row.phase,
      mobileRole: 'metric',
      cell: row => (
        <div className="space-y-1">
          <StatusBadge
            tone={row.phase === 'active' ? 'ok' : row.phase === 'suspended' ? 'bad' : 'warn'}
            label={
              row.phase === 'active'
                ? t('common.active')
                : row.phase === 'suspended'
                  ? bi(locale, 'Suspended', 'معلّق')
                  : bi(locale, 'Expired', 'منتهي الصلاحية')
            }
          />
          {row.expiresAt && (
            <div className="text-[11px] leading-[16px] text-muted tabular-nums">
              <Bdi>{formatDateTime(row.expiresAt, locale)}</Bdi>
            </div>
          )}
        </div>
      ),
    },
    {
      id: 'signIn',
      header: bi(locale, 'Sign-in', 'الدخول'),
      cell: row => (
        <div className="text-[13px] leading-[20px] text-text-2 space-y-0.5">
          <div>
            {row.signIn.password === 'set'
              ? bi(locale, 'Password set', 'كلمة المرور معيّنة')
              : bi(locale, 'Password not set', 'لم تُعيّن بعد')}
          </div>
          {row.signIn.lastLoginAt && (
            <div className="text-[12px] leading-[18px] text-muted tabular-nums">
              <Bdi>{formatDateTime(row.signIn.lastLoginAt, locale)}</Bdi>
            </div>
          )}
        </div>
      ),
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <ActionMenu
          items={[
            {
              id: 'edit',
              label: t('common.edit'),
              icon: <Pencil className="size-4" aria-hidden="true" />,
              onSelect: () => openEditDrawer(row),
            },
            {
              id: 'password-link',
              label: bi(locale, 'Create password link', 'إنشاء رابط كلمة مرور'),
              icon: <KeyRound className="size-4" aria-hidden="true" />,
              disabled: !team?.signIn.available || row.phase !== 'active',
              onSelect: () => { void handleIssuePasswordLink(row) },
            },
            row.status === 'active'
              ? {
                  id: 'suspend',
                  label: bi(locale, 'Suspend', 'تعليق'),
                  icon: <Ban className="size-4" aria-hidden="true" />,
                  onSelect: () => {
                    setSuspendingMember(row)
                    setSuspendReason('')
                    setSuspendError(null)
                    setSuspendRevision(team?.revision ?? '')
                  },
                }
              : {
                  id: 'reinstate',
                  label: bi(locale, 'Reinstate', 'إعادة تفعيل'),
                  icon: <RotateCcw className="size-4" aria-hidden="true" />,
                  onSelect: () => { void handleReinstate(row) },
                },
            {
              id: 'delete',
              label: t('common.delete'),
              icon: <Trash2 className="size-4" aria-hidden="true" />,
              destructive: true,
              onSelect: () => setDeletingMember(row),
            },
          ]}
        />
      ),
    },
  ], [locale, t, team])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={team ? <LiveReadState state="verified" /> : error ? <LiveReadState state="unavailable" /> : undefined}
        primaryAction={{
          label: bi(locale, 'Add team user', 'إضافة عضو فريق'),
          icon: <Plus className="size-4" aria-hidden="true" />,
          disabled: loading || !team,
          onClick: openCreateDrawer,
        }}
      />

      {loading && !team ? (
        <div className="space-y-6" aria-busy="true">
          <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4">
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
          </div>
          <TableSkeleton rows={5} columns={5} />
        </div>
      ) : error && !team ? (
        loadError instanceof ApiError && loadError.reason === 'impersonated_session' ? (
          <ErrorState
            message={bi(locale, 'Team users are managed only when the account owner signs in. A session opened from xWHM cannot change them.', 'يُدار فريق الحساب فقط عند دخول صاحب الحساب بنفسه، ولا يمكن تعديله من جلسة مفتوحة من xWHM.')}
          />
        ) : (
          <ErrorState
            message={error.message}
            unknownOutcome={error.unknownOutcome}
            onRetry={loadTeam}
          />
        )
      ) : team ? (
        <>
          {generatedLink && (
            <Card className="border-ok-line bg-ok-soft">
              <CardHeader
                title={bi(locale, `One-time password link for ${generatedLink.username}`, `رابط تعيين كلمة المرور لـ ${generatedLink.username}`)}
                subtitle={bi(
                  locale,
                  'Share this link privately. It works once and will not be shown again.',
                  'شارك هذا الرابط بشكل خاص. يعمل لمرة واحدة فقط ولن يُعرض مجدداً.',
                )}
                actions={
                  <Button variant="ghost" size="sm" onClick={() => setGeneratedLink(null)}>
                    {t('common.close')}
                  </Button>
                }
              />
              <CardBody className="space-y-3">
                <div className="flex flex-wrap items-center gap-2">
                  <Input
                    value={generatedLink.url}
                    readOnly
                    technicalLtr
                    aria-label={bi(locale, 'Password setup link', 'رابط تعيين كلمة المرور')}
                    className="flex-1 min-w-[240px]"
                  />
                  <Button
                    variant="secondary"
                    leadingIcon={copiedLink ? <Check className="size-4 text-ok" aria-hidden="true" /> : <Copy className="size-4" aria-hidden="true" />}
                    onClick={() => { void handleCopyLink() }}
                  >
                    {copiedLink ? bi(locale, 'Copied', 'تم النسخ') : bi(locale, 'Copy link', 'نسخ الرابط')}
                  </Button>
                </div>
                <p className="text-[12px] leading-[18px] text-text-2 tabular-nums">
                  {bi(locale, 'Expires', 'ينتهي في')}: <Bdi>{formatDateTime(generatedLink.expiresAt, locale)}</Bdi>
                </p>
              </CardBody>
            </Card>
          )}

          <DataTable
            rows={team.members}
            columns={columns}
            getRowId={row => row.id}
            getRowLabel={row => row.username}
            searchable
            searchPlaceholder={bi(locale, 'Search team members...', 'ابحث في أعضاء الفريق...')}
            searchMatcher={(row, q) =>
              row.username.toLowerCase().includes(q)
              || row.contactEmail.toLowerCase().includes(q)
              || row.notes.toLowerCase().includes(q)
            }
            pageSize={25}
            emptyTitle={bi(locale, 'No team members yet', 'لا يوجد أعضاء فريق بعد')}
            emptyDescription={bi(locale, 'Invite team members to delegate Web, Email, Database, or Administrator access.', 'أضف أعضاء فريق لتفويض صلاحيات الويب أو البريد أو قواعد البيانات أو الإدارة.')}
            emptyAction={
              <Button variant="primary" size="sm" onClick={openCreateDrawer}>
                {bi(locale, 'Add team user', 'إضافة عضو فريق')}
              </Button>
            }
          />
          <StatStrip items={stats} />
          {me?.disabledFeatures?.includes('team-audit-log') === false && <TeamActivity />}
        </>
      ) : null}

      <Drawer
        open={drawerOpen}
        onOpenChange={(open) => {
          if (!formSaving) setDrawerOpen(open)
        }}
        title={editingMember ? bi(locale, 'Edit team member', 'تعديل عضو الفريق') : bi(locale, 'Add team user', 'إضافة عضو فريق')}
        description={bi(
          locale,
          'Up to 7 members can hold roles simultaneously. Members set their own password via a one-time link.',
          'يمكن لحد أقصى 7 أعضاء حمل أدوار في الوقت نفسه. يضبط العضو كلمة مروره عبر رابط لمرة واحدة.',
        )}
        footer={
          <>
            <Button variant="secondary" onClick={() => setDrawerOpen(false)} disabled={formSaving}>
              {t('common.cancel')}
            </Button>
            <Button
              type="submit"
              form="team-member-form"
              variant="primary"
              loading={formSaving}
              disabled={formSaving}
            >
              {editingMember ? t('common.save') : t('common.create')}
            </Button>
          </>
        }
      >
        <form id="team-member-form" className="ds-form" onSubmit={(e) => { void handleSaveMember(e) }} noValidate>
          {!editingMember ? (
            <Field
              label={t('auth.usernameLabel')}
              required
              hint={bi(locale, 'Lowercase letters, digits, dots, underscores, or hyphens.', 'أحرف إنجليزية صغيرة وأرقام ونقاط وشرطات.')}
            >
              {({ id }) => (
                <Input
                  id={id}
                  value={username}
                  onChange={e => setUsername(e.target.value)}
                  disabled={formSaving}
                  placeholder="member"
                  technicalLtr
                  autoComplete="off"
                  autoFocus
                />
              )}
            </Field>
          ) : (
            <div className="rounded-control border border-line bg-subtle px-3 py-2 font-mono text-[14px] leading-[22px] text-text">
              <Bdi>{editingMember.username}</Bdi>
            </div>
          )}

          <Field label={bi(locale, 'Contact email', 'البريد الإلكتروني للتواصل')} required>
            {({ id }) => (
              <Input
                id={id}
                type="email"
                value={contactEmail}
                onChange={e => setContactEmail(e.target.value)}
                disabled={formSaving}
                placeholder="member@example.com"
                technicalLtr
                autoComplete="email"
              />
            )}
          </Field>

          <div className="pt-2 border-t border-line space-y-2">
            <p className="text-[14px] leading-[22px] font-medium text-text">
              {bi(locale, 'Delegated roles', 'الأدوار المفوضة')}
            </p>
            {TEAM_ROLE_DEFS.map(def => (
              <Switch
                key={def.id}
                checked={roles.includes(def.id)}
                onCheckedChange={checked => toggleRole(def.id, checked)}
                disabled={formSaving}
                label={bi(locale, def.en, def.ar)}
                description={bi(locale, def.descEn, def.descAr)}
              />
            ))}
          </div>

          <Field label={bi(locale, 'Notes', 'ملاحظات')} hint={bi(locale, 'Optional, max 100 characters.', 'اختياري، بحد أقصى 100 حرف.')}>
            {({ id }) => (
              <Input
                id={id}
                value={notes}
                onChange={e => setNotes(e.target.value)}
                disabled={formSaving}
                maxLength={100}
              />
            )}
          </Field>

          <Field
            label={bi(locale, 'Access expires at', 'تاريخ انتهاء الصلاحية')}
            hint={bi(locale, 'Leave empty for non-expiring access.', 'اتركه فارغاً لصلاحية مفتوحة.')}
          >
            {({ id }) => (
              <Input
                id={id}
                type="datetime-local"
                value={expiresLocal}
                onChange={e => setExpiresLocal(e.target.value)}
                disabled={formSaving}
                technicalLtr
              />
            )}
          </Field>

          {expiresLocal.trim() !== '' && (
            <Field label={bi(locale, 'Expiry reason', 'سبب انتهاء الصلاحية')}>
              {({ id }) => (
                <Input
                  id={id}
                  value={expiryReason}
                  onChange={e => setExpiryReason(e.target.value)}
                  disabled={formSaving}
                  maxLength={100}
                />
              )}
            </Field>
          )}

          {formError && <ErrorState message={formError} />}
        </form>
      </Drawer>

      <Dialog
        open={suspendingMember !== null}
        onOpenChange={(open) => {
          if (!suspendPending && !open) setSuspendingMember(null)
        }}
        title={bi(locale, 'Suspend team member', 'تعليق عضو الفريق')}
        description={
          suspendingMember
            ? bi(locale, `Suspending ${suspendingMember.username} revokes active sessions immediately.`, `سيؤدي تعليق ${suspendingMember.username} إلى إنهاء جلساته النشطة فوراً.`)
            : undefined
        }
        footer={
          <>
            <Button variant="secondary" onClick={() => setSuspendingMember(null)} disabled={suspendPending}>
              {t('common.cancel')}
            </Button>
            <Button
              type="submit"
              form="suspend-member-form"
              variant="danger"
              loading={suspendPending}
              disabled={suspendPending}
            >
              {bi(locale, 'Suspend', 'تعليق')}
            </Button>
          </>
        }
      >
        <form id="suspend-member-form" className="ds-form" onSubmit={(e) => { void handleSuspendConfirm(e) }} noValidate>
          <Field label={bi(locale, 'Suspension reason', 'سبب التعليق')} required>
            {({ id }) => (
              <Input
                id={id}
                value={suspendReason}
                onChange={e => setSuspendReason(e.target.value)}
                disabled={suspendPending}
                maxLength={100}
                autoFocus
              />
            )}
          </Field>
          {suspendError && <ErrorState message={suspendError} />}
        </form>
      </Dialog>

      <ConfirmDialog
        open={deletingMember !== null}
        onOpenChange={(open) => {
          if (!open) setDeletingMember(null)
        }}
        title={bi(locale, 'Remove team member', 'إزالة عضو الفريق')}
        description={bi(
          locale,
          'This removes the team member and revokes their active sessions and credentials. Type their username to confirm.',
          'سيؤدي هذا إلى إزالة عضو الفريق وإنهاء جلساته وبيانات دخوله. اكتب اسم المستخدم للتأكيد.',
        )}
        targetLabel={deletingMember?.username}
        requireTypedTarget
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={handleDeleteMember}
      />
    </div>
  )
}

export default ManageTeamPage
