import { RefreshCw, Save } from 'lucide-react'
import { useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  DataTable,
  ErrorState,
  Field,
  LiveFormNotice,
  LiveReadState,
  PageHeader,
  Select,
  Skeleton,
  StatusBadge,
  Switch,
  Tabs,
  Wizard,
  useToast,
  type DataTableColumn,
  type WizardStep,
} from '../../../components/index.ts'
import { useWizardReview } from '../../../components/Wizard.tsx'
import { ApiError, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { hostServiceTone, type HostServiceRow } from '../../../lib/host-services.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import {
  extractErrorInfo,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

type ServerProfileId = 'full' | 'dns-only' | 'mail-only' | 'database'
type ServerRoleName = 'web' | 'mail' | 'spam' | 'dns' | 'ftp' | 'mysql' | 'postgresql'

interface RoleProfileResponse {
  readonly revision: string
  readonly state: {
    readonly profile: ServerProfileId
    readonly optional: readonly ServerRoleName[]
    readonly dnsServer: 'powerdns' | 'disabled'
    readonly ftpServer: 'pure-ftpd' | 'disabled'
  }
  readonly effective?: readonly ServerRoleName[]
}

interface RoleReviewResponse {
  readonly revision: string
  readonly changes: readonly { readonly role: string; readonly change: 'enable' | 'disable' }[]
  readonly effective?: readonly string[]
  readonly noChanges: boolean
}

interface RoleObservationResponse {
  readonly observedAt: string
  readonly services: {
    readonly state: string
    readonly items: readonly HostServiceRow[]
  }
}

const PROFILE_ROLES: Record<ServerProfileId, { enabled: readonly ServerRoleName[]; optional: readonly ServerRoleName[] }> = {
  full: { enabled: ['web', 'mail', 'spam', 'dns', 'ftp', 'mysql'], optional: ['postgresql'] },
  'dns-only': { enabled: ['dns'], optional: ['mail', 'mysql'] },
  'mail-only': { enabled: ['mail', 'spam'], optional: ['dns', 'mysql'] },
  database: { enabled: ['mysql'], optional: ['postgresql', 'dns'] },
}

export default function ServerRolePage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()

  const { data, loading, error: loadError, reload: loadAll } = useLiveResource(
    async (signal) => {
      const [profileRes, obsRes] = await Promise.allSettled([
        apiGet<RoleProfileResponse>('/api/server/role-profile', { signal }),
        apiGet<RoleObservationResponse>('/api/server/server-observation/role', { signal }),
      ])
      if (profileRes.status === 'rejected') throw profileRes.reason
      return {
        roleData: profileRes.value,
        obsData: obsRes.status === 'fulfilled' ? obsRes.value : null,
        obsFailure: obsRes.status === 'rejected' ? (obsRes.reason as unknown) : null,
      }
    },
    { topics: ['state', 'job', 'host:services'] },
  )
  const roleData = data?.roleData ?? null
  const obsData = data?.obsData ?? null
  const error = loadError ? extractErrorInfo(loadError, locale) : null
  const obsError = data?.obsFailure ? extractErrorInfo(data.obsFailure, locale) : null

  const savedProfile = useMemo(
    () =>
      roleData
        ? { profile: roleData.state.profile, optionalRoles: [...roleData.state.optional], revision: roleData.revision }
        : null,
    [roleData],
  )
  const profileForm = useLiveForm(savedProfile, {
    profile: 'full' as ServerProfileId,
    optionalRoles: [] as ServerRoleName[],
    revision: '',
  })
  const { profile, optionalRoles } = profileForm.values
  const setProfile = (value: ServerProfileId) => profileForm.set('profile', value)
  const setOptionalRoles = (update: (prev: ServerRoleName[]) => ServerRoleName[]) =>
    profileForm.setValues((current) => ({ ...current, optionalRoles: update(current.optionalRoles) }))

  const savedDaemons = useMemo(
    () =>
      roleData
        ? { dnsServer: roleData.state.dnsServer, ftpServer: roleData.state.ftpServer, revision: roleData.revision }
        : null,
    [roleData],
  )
  const daemonsForm = useLiveForm(savedDaemons, {
    dnsServer: 'powerdns' as 'powerdns' | 'disabled',
    ftpServer: 'pure-ftpd' as 'pure-ftpd' | 'disabled',
    revision: '',
  })
  const { dnsServer, ftpServer } = daemonsForm.values
  const setDnsServer = (value: 'powerdns' | 'disabled') => daemonsForm.set('dnsServer', value)
  const setFtpServer = (value: 'pure-ftpd' | 'disabled') => daemonsForm.set('ftpServer', value)

  const { preflightKey, publish, review } = useWizardReview<RoleReviewResponse>(
    profile, optionalRoles, profileForm.values.revision, roleData?.revision,
  )
  const canApply = Boolean(review && !review.noChanges && !profileForm.changedUnderneath
    && review.revision && review.revision === profileForm.values.revision && review.revision === roleData?.revision)
  const dryRunPlan = profileForm.dirty && !review ? [] : !review || review.noChanges
    ? [translate(locale, 'xwhmServer.serverRole.currentConfiguration')]
    : review.changes.length === 0
      ? [translate(locale, 'xwhmServer.serverRole.onlySavedProfileChanges')]
      : review.changes.map(c => `${c.change === 'enable' ? '+' : '-'} ${stateLabel(locale, c.role)}`)
  const [submittingProfile, setSubmittingProfile] = useState(false)
  const [savingDaemons, setSavingDaemons] = useState(false)

  const handleProfileChange = (nextProfile: ServerProfileId) => {
    setProfile(nextProfile)
    const allowed = PROFILE_ROLES[nextProfile].optional
    setOptionalRoles((prev) => prev.filter((r) => allowed.includes(r)))
  }

  const toggleOptionalRole = (role: ServerRoleName, enabled: boolean) => {
    setOptionalRoles((prev) => {
      if (enabled) return prev.includes(role) ? prev : [...prev, role]
      return prev.filter((r) => r !== role)
    })
  }

  const handlePreflight = async (signal: AbortSignal): Promise<{ readonly ok: boolean; readonly message: string }> => {
    const res = await apiPost<RoleReviewResponse>('/api/server/role-profile/review', {
      profile,
      optional: optionalRoles,
    }, { signal })
    if (!res.revision || res.revision !== profileForm.values.revision || profileForm.changedUnderneath) {
      return { ok: false, message: translate(locale, 'xwhmServer.serverRole.settingsChangedReloadCurrentProfile') }
    }
    publish(signal, res)
    if (res.noChanges) {
      return { ok: false, message: translate(locale, 'xwhmServer.serverRole.currentConfiguration') }
    }
    return {
      ok: true,
      message: res.changes.length === 0
        ? translate(locale, 'xwhmServer.serverRole.noServiceChangesNeeded')
        : translate(locale, 'xwhmServer.serverRole.changescountRoleTransitionSStaged', { changesCount: res.changes.length }),
    }
  }

  const handleSubmitProfile = async () => {
    if (!roleData || !canApply || !review || submittingProfile) return
    setSubmittingProfile(true)
    try {
      const saved = await apiPut<{ revision: string; savedOnly: readonly unknown[] }>('/api/server/role-profile', {
        profile,
        optional: optionalRoles,
        expectedRevision: review.revision,
      })
      if (!saved?.revision || !Array.isArray(saved.savedOnly)) {
        throw new ApiError(200, t('states.unknownOutcomeBody'), { verificationRequired: true })
      }
      profileForm.markSaved()
      pushToast({
        tone: 'ok',
        title: translate(locale, 'xwhmServer.serverRole.serverRoleProfileUpdated'),
        description: saved.savedOnly.length
          ? translate(locale, 'xwhmServer.serverRole.profileSavedManageRemainingServices')
          : undefined,
      })
      await loadAll()
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: parsed.unknownOutcome ? t('states.unknownOutcomeTitle') : translate(locale, 'xwhmServer.serverRole.roleProfileUpdateFailed'),
        description: parsed.message,
      })
    } finally {
      setSubmittingProfile(false)
    }
  }

  const handleSaveDaemons = async () => {
    if (!roleData) return
    setSavingDaemons(true)
    try {
      await apiPut('/api/server/service-selection', {
        dnsServer,
        ftpServer,
        expectedRevision: daemonsForm.values.revision,
      })
      daemonsForm.markSaved()
      pushToast({
        tone: 'ok',
        title: translate(locale, 'xwhmServer.serverRole.serviceDaemonsUpdated'),
      })
      await loadAll()
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: translate(locale, 'xwhmServer.serverRole.failedSaveServiceSelection'),
        description: parsed.message,
      })
    } finally {
      setSavingDaemons(false)
    }
  }

  const profileDefinition = PROFILE_ROLES[profile]

  const profileOptions = useMemo(
    () => [
      { value: 'full', label: translate(locale, 'xwhmServer.serverRole.fullHostingServerWebMail') },
      { value: 'dns-only', label: translate(locale, 'xwhmServer.serverRole.dnsonlyNameserver') },
      { value: 'mail-only', label: translate(locale, 'xwhmServer.serverRole.mailAntispamServer') },
      { value: 'database', label: translate(locale, 'xwhmServer.serverRole.dedicatedDatabaseServer') },
    ],
    [locale],
  )

  const wizardSteps = useMemo<WizardStep[]>(
    () => [
      {
        id: 'profile',
        title: translate(locale, 'xwhmServer.serverRole.selectProfile'),
        description: translate(locale, 'xwhmServer.serverRole.choosePrimaryServerProfileDefining'),
        content: (
          <div className="ds-form">
            <LiveFormNotice form={profileForm} />
            <Field label={translate(locale, 'xwhmServer.serverRole.serverRoleProfile')} required>
              {({ id }) => (
                <Select
                  id={id}
                  value={profile}
                  onValueChange={(v) => handleProfileChange(v as ServerProfileId)}
                  options={profileOptions}
                />
              )}
            </Field>
            <div className="flex flex-wrap gap-2 pt-2">
              {profileDefinition.enabled.map((role) => (
                <StatusBadge key={role} tone="ok" label={stateLabel(locale, role)} />
              ))}
            </div>
          </div>
        ),
      },
      {
        id: 'optional',
        title: translate(locale, 'xwhmServer.serverRole.optionalRoles'),
        description: translate(locale, 'xwhmServer.serverRole.enableOptionalWorkloadsOfferedProfile'),
        content: (
          <div className="space-y-3">
            {profileDefinition.optional.map((role) => (
              <Switch
                key={role}
                checked={optionalRoles.includes(role)}
                onCheckedChange={(checked) => toggleOptionalRole(role, checked)}
                label={role.toUpperCase()}
                description={translate(locale, 'xwhmServer.serverRole.allowRoleServiceManagementNode', { role })}
              />
            ))}
          </div>
        ),
      },
      {
        id: 'review',
        title: translate(locale, 'xwhmServer.serverRole.reviewApply'),
        description: translate(locale, 'xwhmServer.serverRole.runPreflightCheckInspectRole'),
        content: (
          <div className="text-[14px] text-text-2">
            {translate(locale, 'xwhmServer.serverRole.applyingRoleProfileReconcilesService')}
          </div>
        ),
      },
    ],
    [locale, optionalRoles, profile, profileDefinition, profileForm.changedUnderneath, profileOptions],
  )

  const serviceColumns = useMemo<DataTableColumn<RoleObservationResponse['services']['items'][number]>[]>(
    () => [
      {
        id: 'label',
        header: translate(locale, 'xwhmServer.serverRole.service'),
        mobileRole: 'primary',
        sortValue: (row) => row.label,
        cell: (row) => <span className="font-medium">{row.label}</span>,
      },
      {
        id: 'unit',
        header: translate(locale, 'xwhmServer.common.systemdUnit'),
        mobileRole: 'secondary',
        cell: (row) => row.unit
          ? <span className="font-mono text-[13px]"><Bdi>{row.unit}</Bdi></span>
          : <span className="text-muted">—</span>,
      },
      {
        id: 'state',
        header: translate(locale, 'xwhmServer.serverRole.runtimeState'),
        mobileRole: 'metric',
        cell: (row) => (
          <StatusBadge
            tone={hostServiceTone(row.state)}
            label={stateLabel(locale, row.state)}
          />
        ),
      },
    ],
    [locale],
  )

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => void loadAll(),
          },
        ]}
      />

      {loading ? (
        <Skeleton heightClass="h-60" />
      ) : error ? (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={() => void loadAll()}
        />
      ) : (
        <Tabs
          defaultValue="profile"
          items={[
            {
              value: 'profile',
              label: translate(locale, 'xwhmServer.serverRole.roleProfileWizard'),
              content: (
                <Wizard
                  steps={wizardSteps}
                  summaryItems={[
                    { label: translate(locale, 'xwhmServer.serverRole.profile'), value: profileOptions.find((o) => o.value === profile)?.label ?? profile },
                    {
                      label: translate(locale, 'xwhmServer.serverRole.optionalRoles'),
                      value: optionalRoles.length > 0 ? optionalRoles.map((role) => stateLabel(locale, role)).join(', ') : translate(locale, 'xwhmServer.common.none'),
                    },
                    { label: translate(locale, 'xwhmServer.serverRole.dnsDaemon'), value: dnsServer === 'powerdns' ? <Bdi>PowerDNS</Bdi> : stateLabel(locale, dnsServer) },
                    { label: translate(locale, 'xwhmServer.serverRole.ftpDaemon'), value: ftpServer === 'pure-ftpd' ? <Bdi>Pure-FTPd</Bdi> : stateLabel(locale, ftpServer) },
                  ]}
                  preflightKey={preflightKey}
                  submitDisabled={!canApply}
                  // The saved profile needs no review: the server is asked once something differs from it.
                  onPreflight={profileForm.dirty ? handlePreflight : undefined}
                  dryRunPlan={dryRunPlan}
                  submitLabel={translate(locale, 'xwhmServer.serverRole.applyRoleProfile')}
                  onSubmit={handleSubmitProfile}
                  submitting={submittingProfile}
                />
              ),
            },
            {
              value: 'daemons',
              label: translate(locale, 'xwhmServer.serverRole.dnsFtpDaemons'),
              content: (
                <Card>
                  <CardHeader
                    title={translate(locale, 'xwhmServer.serverRole.dnsFtpDaemonSelection')}
                    subtitle={translate(locale, 'xwhmServer.serverRole.selectActiveDnsFtpServer')}
                  />
                  <CardBody className="grid grid-cols-1 items-start gap-4 sm:grid-cols-2">
                    <LiveFormNotice form={daemonsForm} className="sm:col-span-2" />
                    <Field label={translate(locale, 'xwhmServer.serverRole.dnsServerDaemon')}>
                      {({ id }) => (
                        <Select
                          id={id}
                          value={dnsServer}
                          onValueChange={(v) => setDnsServer(v as 'powerdns' | 'disabled')}
                          options={[
                            { value: 'powerdns', label: 'PowerDNS' },
                            { value: 'disabled', label: translate(locale, 'xwhmServer.common.disabled') },
                          ]}
                        />
                      )}
                    </Field>

                    <Field label={translate(locale, 'xwhmServer.serverRole.ftpServerDaemon')}>
                      {({ id }) => (
                        <Select
                          id={id}
                          value={ftpServer}
                          onValueChange={(v) => setFtpServer(v as 'pure-ftpd' | 'disabled')}
                          options={[
                            { value: 'pure-ftpd', label: 'Pure-FTPd' },
                            { value: 'disabled', label: translate(locale, 'xwhmServer.common.disabled') },
                          ]}
                        />
                      )}
                    </Field>
                  </CardBody>
                  <CardFooter>
                    <Button
                      variant="primary"
                      leadingIcon={<Save className="size-4" />}
                      loading={savingDaemons}
                      onClick={() => void handleSaveDaemons()}
                    >
                      {translate(locale, 'xwhmServer.serverRole.saveDaemonSelection')}
                    </Button>
                  </CardFooter>
                </Card>
              ),
            },
            {
              value: 'services',
              label: translate(locale, 'xwhmServer.serverRole.observedRoleServices'),
              content: obsError ? (
                <ErrorState
                  tone="warn"
                  title={t('states.partialDataTitle')}
                  message={obsError.message}
                  unknownOutcome={obsError.unknownOutcome}
                  onRetry={() => void loadAll()}
                />
              ) : (
                <DataTable
                  rows={[...(obsData?.services.items ?? [])]}
                  columns={serviceColumns}
                  getRowId={(r) => r.id}
                  getRowLabel={(r) => r.label}
                  searchable
                  emptyTitle={translate(locale, 'xwhmServer.serverRole.noRoleServiceStatesAvailable')}
                  emptyDescription={translate(locale, 'xwhmServer.serverRole.hostServiceUnitStateAppear')}
                />
              ),
            },
          ]}
        />
      )}
    </div>
  )
}
