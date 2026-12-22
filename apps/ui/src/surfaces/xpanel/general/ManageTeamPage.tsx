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
import { Bdi, DateCell } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Form } from '../../../components/Form.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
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
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import { buildBreadcrumbs, extractErrorMessage, type WorkspacePageProps } from './shared.tsx'
import { TeamActivity } from './TeamActivity.tsx'
import './messages.ts'

type TeamRole = 'administrator' | 'database' | 'email' | 'web'

const TEAM_ROLE_DEFS: readonly { readonly id: TeamRole; readonly name: string; readonly description: string }[] = [
  { id: 'administrator', name: 'xpanelGeneral.manageTeam.roleDefs.administrator.name', description: 'xpanelGeneral.manageTeam.roleDefs.administrator.description' },
  { id: 'database', name: 'xpanelGeneral.manageTeam.roleDefs.database.name', description: 'xpanelGeneral.manageTeam.roleDefs.database.description' },
  { id: 'email', name: 'xpanelGeneral.manageTeam.roleDefs.email.name', description: 'xpanelGeneral.manageTeam.roleDefs.email.description' },
  { id: 'web', name: 'xpanelGeneral.manageTeam.roleDefs.web.name', description: 'xpanelGeneral.manageTeam.roleDefs.web.description' },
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
  return def ? translate(locale, def.name) : role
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
      setFormError(translate(locale, 'xpanelGeneral.manageTeam.contactEmailRequired'))
      return
    }
    if (!editingMember && !username.trim()) {
      setFormError(translate(locale, 'xpanelGeneral.common.usernameRequired'))
      return
    }

    let expiresAtIso: string | null = null
    if (expiresLocal.trim()) {
      const parsed = new Date(expiresLocal.trim())
      if (Number.isNaN(parsed.getTime())) {
        setFormError(translate(locale, 'xpanelGeneral.manageTeam.invalidExpiryDateTime'))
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
          title: translate(locale, 'xpanelGeneral.manageTeam.teamMemberUpdated'),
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
          title: translate(locale, 'xpanelGeneral.manageTeam.teamMemberAdded'),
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
        title: translate(locale, 'xpanelGeneral.manageTeam.passwordLinkCreated'),
        description: member.username,
        tone: 'ok',
      })
    } catch (err) {
      const parsed = extractErrorMessage(err, locale)
      pushToast({
        title: translate(locale, 'xpanelGeneral.manageTeam.couldNotCreatePasswordLink'),
        description: parsed.message,
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
      })
    }
  }

  const handleSuspendConfirm = async (event: React.FormEvent) => {
    event.preventDefault()
    if (!team || !suspendingMember || suspendPending) return
    const reason = suspendReason.trim()
    setSuspendPending(true)
    setSuspendError(null)
    try {
      await apiPost<TeamViewResponse>(
        `/api/account/team/${encodeURIComponent(suspendingMember.id)}/suspend`,
        { expectedRevision: suspendRevision, ...(reason ? { reason } : {}) },
      )
      await loadTeam()
      setSuspendingMember(null)
      setSuspendReason('')
      pushToast({
        title: translate(locale, 'xpanelGeneral.manageTeam.teamMemberSuspended'),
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
        title: translate(locale, 'xpanelGeneral.manageTeam.teamMemberReinstated'),
        description: member.username,
        tone: 'ok',
      })
    } catch (err) {
      const parsed = extractErrorMessage(err, locale)
      pushToast({
        title: translate(locale, 'xpanelGeneral.manageTeam.couldNotReinstateMember'),
        description: parsed.message,
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
      })
    }
  }

  const handleDeleteMember = async () => {
    if (!team || !deletingMember) return
    await apiDelete<TeamViewResponse>(
      `/api/account/team/${encodeURIComponent(deletingMember.id)}`,
      { expectedRevision: team.revision },
    )
    await loadTeam()
    pushToast({
      title: translate(locale, 'xpanelGeneral.manageTeam.teamMemberRemoved'),
      description: deletingMember.username,
      tone: 'ok',
    })
  }

  const handleCopyLink = async () => {
    if (!generatedLink) return
    try {
      await navigator.clipboard.writeText(generatedLink.url)
      setCopiedLink(true)
      pushToast({ title: translate(locale, 'xpanelGeneral.manageTeam.linkCopied'), tone: 'ok' })
    } catch {
      pushToast({ title: translate(locale, 'xpanelGeneral.manageTeam.copyFieldAbove'), tone: 'info' })
    }
  }

  const stats = useMemo<StatItem[]>(() => {
    const members = team?.members ?? []
    const activeCount = members.filter(m => m.phase === 'active').length
    return [
      {
        id: 'members',
        label: translate(locale, 'xpanelGeneral.manageTeam.teamMembers'),
        value: team ? formatNumber(members.length, locale) : '—',
        helper: team ? `${translate(locale, 'xpanelGeneral.common.limit')}: ${formatNumber(team.limits.members, locale)}` : undefined,
      },
      {
        id: 'role-holders',
        label: translate(locale, 'xpanelGeneral.manageTeam.roleHolders'),
        value: team ? `${formatNumber(team.limits.roleHoldersUsed, locale)} / ${formatNumber(team.limits.roleHolders, locale)}` : '—',
        helper: translate(locale, 'xpanelGeneral.manageTeam.maxMembersHoldingRoles'),
      },
      {
        id: 'active',
        label: translate(locale, 'xpanelGeneral.manageTeam.activeMembers'),
        value: team ? formatNumber(activeCount, locale) : '—',
      },
      {
        id: 'signin',
        label: translate(locale, 'xpanelGeneral.manageTeam.teamSignin'),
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
      header: translate(locale, 'xpanelGeneral.manageTeam.roles'),
      mobileRole: 'secondary',
      cell: row => (
        <div className="flex flex-wrap items-center gap-1.5">
          {row.roles.length === 0 ? (
            <StatusBadge tone="neutral" label={translate(locale, 'xpanelGeneral.manageTeam.noTools')} />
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
                  ? translate(locale, 'xpanelGeneral.common.suspended')
                  : translate(locale, 'xpanelGeneral.manageTeam.expired')
            }
          />
          {row.expiresAt && (
            <div className="text-[11px] leading-[16px] text-muted tabular-nums">
              <DateCell>{formatDateTime(row.expiresAt, locale)}</DateCell>
            </div>
          )}
        </div>
      ),
    },
    {
      id: 'signIn',
      header: translate(locale, 'xpanelGeneral.manageTeam.signin'),
      cell: row => (
        <div className="text-[13px] leading-[20px] text-text-2 space-y-0.5">
          <div>
            {row.signIn.password === 'set'
              ? translate(locale, 'xpanelGeneral.manageTeam.passwordSet')
              : translate(locale, 'xpanelGeneral.manageTeam.passwordNotSet')}
          </div>
          {row.signIn.lastLoginAt && (
            <div className="text-[12px] leading-[18px] text-muted tabular-nums">
              <DateCell>{formatDateTime(row.signIn.lastLoginAt, locale)}</DateCell>
            </div>
          )}
        </div>
      ),
    },
  ], [locale, t])

  const rowActions = useMemo<readonly RowAction<TeamMemberRow>[]>(() => [
    {
      id: 'menu',
      action: row => (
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
              label: translate(locale, 'xpanelGeneral.manageTeam.createPasswordLink'),
              icon: <KeyRound className="size-4" aria-hidden="true" />,
              disabled: !team?.signIn.available || row.phase !== 'active',
              onSelect: () => { void handleIssuePasswordLink(row) },
            },
            row.status === 'active'
              ? {
                  id: 'suspend',
                  label: translate(locale, 'xpanelGeneral.manageTeam.suspend'),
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
                  label: translate(locale, 'xpanelGeneral.manageTeam.reinstate'),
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
          label: translate(locale, 'xpanelGeneral.manageTeam.addTeamUser'),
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
            title={translate(locale, 'xpanelGeneral.manageTeam.teamUsersManagedOnlyWhen')}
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
                title={translate(locale, 'xpanelGeneral.manageTeam.onetimePasswordLinkUsername', { username: generatedLink.username })}
                subtitle={translate(locale, 'xpanelGeneral.manageTeam.shareLinkPrivatelyWorksOnce')}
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
                    aria-label={translate(locale, 'xpanelGeneral.manageTeam.passwordSetupLink')}
                    className="flex-1 min-w-[240px]"
                  />
                  <Button
                    variant="secondary"
                    leadingIcon={copiedLink ? <Check className="size-4 text-ok" aria-hidden="true" /> : <Copy className="size-4" aria-hidden="true" />}
                    onClick={() => { void handleCopyLink() }}
                  >
                    {copiedLink ? translate(locale, 'xpanelGeneral.manageTeam.copied') : translate(locale, 'xpanelGeneral.manageTeam.copyLink')}
                  </Button>
                </div>
                <p className="text-[12px] leading-[18px] text-text-2 tabular-nums">
                  {translate(locale, 'xpanelGeneral.manageTeam.expires')}: <Bdi>{formatDateTime(generatedLink.expiresAt, locale)}</Bdi>
                </p>
              </CardBody>
            </Card>
          )}

          <DataTable
            rows={team.members}
            columns={columns}
            rowActions={rowActions}
            getRowId={row => row.id}
            getRowLabel={row => row.username}
            searchable
            searchPlaceholder={translate(locale, 'xpanelGeneral.manageTeam.searchTeamMembers')}
            searchMatcher={(row, q) =>
              row.username.toLowerCase().includes(q)
              || row.contactEmail.toLowerCase().includes(q)
              || row.notes.toLowerCase().includes(q)
            }
            pageSize={25}
            emptyTitle={translate(locale, 'xpanelGeneral.manageTeam.noTeamMembersYet')}
            emptyDescription={translate(locale, 'xpanelGeneral.manageTeam.inviteTeamMembersDelegateWeb')}
            emptyAction={
              <Button variant="primary" size="sm" onClick={openCreateDrawer}>
                {translate(locale, 'xpanelGeneral.manageTeam.addTeamUser')}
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
        title={editingMember ? translate(locale, 'xpanelGeneral.manageTeam.editTeamMember') : translate(locale, 'xpanelGeneral.manageTeam.addTeamUser')}
        description={translate(locale, 'xpanelGeneral.manageTeam.up7MembersHoldRoles')}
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
        <Form id="team-member-form" className="ds-form" onSubmit={(e) => { void handleSaveMember(e) }}>
          {!editingMember ? (
            <Field
              label={t('auth.usernameLabel')}
              required
              hint={translate(locale, 'xpanelGeneral.manageTeam.lowercaseLettersDigitsDotsUnderscores')}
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

          <Field label={translate(locale, 'xpanelGeneral.manageTeam.contactEmail')} required>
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
              {translate(locale, 'xpanelGeneral.manageTeam.delegatedRoles')}
            </p>
            {TEAM_ROLE_DEFS.map(def => (
              <Switch
                key={def.id}
                checked={roles.includes(def.id)}
                onCheckedChange={checked => toggleRole(def.id, checked)}
                disabled={formSaving}
                label={translate(locale, def.name)}
                description={translate(locale, def.description)}
              />
            ))}
          </div>

          <Field label={translate(locale, 'xpanelGeneral.manageTeam.notes')} hint={translate(locale, 'xpanelGeneral.manageTeam.optionalMax100Characters')}>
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
            label={translate(locale, 'xpanelGeneral.manageTeam.accessExpires')}
            hint={translate(locale, 'xpanelGeneral.manageTeam.leaveEmptyNonexpiringAccess')}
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
            <Field label={translate(locale, 'xpanelGeneral.manageTeam.expiryReasonOptional')}>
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
        </Form>
      </Drawer>

      <Dialog
        open={suspendingMember !== null}
        onOpenChange={(open) => {
          if (!suspendPending && !open) setSuspendingMember(null)
        }}
        title={translate(locale, 'xpanelGeneral.manageTeam.suspendTeamMember')}
        description={
          suspendingMember
            ? translate(locale, 'xpanelGeneral.manageTeam.suspendingUsernameRevokesActiveSessions', { username: suspendingMember.username })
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
              {translate(locale, 'xpanelGeneral.manageTeam.suspend')}
            </Button>
          </>
        }
      >
        <Form id="suspend-member-form" className="ds-form" onSubmit={(e) => { void handleSuspendConfirm(e) }}>
          <Field label={translate(locale, 'xpanelGeneral.manageTeam.noteOptional')}>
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
        </Form>
      </Dialog>

      <ConfirmDialog
        reversible={false}
        open={deletingMember !== null}
        onOpenChange={(open) => {
          if (!open) setDeletingMember(null)
        }}
        title={translate(locale, 'xpanelGeneral.manageTeam.removeTeamMember')}
        description={translate(locale, 'xpanelGeneral.manageTeam.teamMemberRemovedTheirSessions')}
        targetLabel={deletingMember?.username ?? ''}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={handleDeleteMember}
      />
    </div>
  )
}

export default ManageTeamPage
