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
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import {
  bi,
  extractErrorInfo,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'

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
    readonly items: readonly {
      readonly id: string
      readonly label: string
      readonly unit: string
      readonly state: string
    }[]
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
  const dryRunPlan = !review ? [] : review.noChanges
    ? [bi(locale, 'This is the current configuration.', 'هذا هو الإعداد الحالي.')]
    : review.changes.length === 0
      ? [bi(locale, 'Only the saved profile changes.', 'سيتغير ملف الإعدادات المحفوظ فقط.')]
      : review.changes.map(c => `${c.change === 'enable' ? '+' : '-'} ${stateLabel(locale, c.role)}`)
  const [submittingProfile, setSubmittingProfile] = useState(false)
  const [savingDaemons, setSavingDaemons] = useState(false)
  const [jobProgress, setJobProgress] = useState<{ status: 'running' | 'succeeded' | 'failed' | 'warning'; message: string } | null>(null)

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
      return { ok: false, message: bi(locale, 'Settings changed. Reload the current profile.', 'تغيّرت الإعدادات. أعِد تحميل الملف الحالي.') }
    }
    publish(signal, res)
    if (res.noChanges) {
      return { ok: false, message: bi(locale, 'This is the current configuration.', 'هذا هو الإعداد الحالي.') }
    }
    return {
      ok: true,
      message: res.changes.length === 0
        ? bi(locale, 'No service changes needed', 'لا توجد تغييرات خدمات مطلوبة')
        : bi(locale, `${res.changes.length} role transition(s) staged`, `تم تجهيز ${res.changes.length} تغييرات في الأدوار`),
    }
  }

  const handleSubmitProfile = async () => {
    if (!roleData || !canApply || !review || submittingProfile) return
    setSubmittingProfile(true)
    setJobProgress({
      status: 'running',
      message: bi(locale, 'Applying server role profile…', 'جارٍ تطبيق ملف أدوار الخادم…'),
    })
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
      setJobProgress({
        status: 'succeeded',
        message: saved.savedOnly.length
          ? bi(locale, 'Profile saved. Manage the remaining services in Service Manager.', 'حُفظ ملف الأدوار. أدِر الخدمات المتبقية من مدير الخدمات.')
          : bi(locale, 'Server role profile saved.', 'حُفظ ملف أدوار الخادم.'),
      })
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Server role profile updated', 'تم تحديث ملف أدوار الخادم'),
      })
      await loadAll()
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      setJobProgress({ status: parsed.unknownOutcome ? 'warning' : 'failed', message: parsed.message })
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: parsed.unknownOutcome ? t('states.unknownOutcomeTitle') : bi(locale, 'Role profile update failed', 'فشل تحديث ملف الأدوار'),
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
        title: bi(locale, 'Service daemons updated', 'تم تحديث خدمات النظام'),
      })
      await loadAll()
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Failed to save service selection', 'تعذر حفظ اختيار الخدمات'),
        description: parsed.message,
      })
    } finally {
      setSavingDaemons(false)
    }
  }

  const profileDefinition = PROFILE_ROLES[profile]

  const profileOptions = useMemo(
    () => [
      { value: 'full', label: bi(locale, 'Full hosting server (Web, Mail, DNS, FTP, MySQL)', 'خادم استضافة كامل (ويب، بريد، DNS، FTP، MySQL)') },
      { value: 'dns-only', label: bi(locale, 'DNS-only nameserver', 'خادم DNS فقط') },
      { value: 'mail-only', label: bi(locale, 'Mail & anti-spam server', 'خادم بريد ومكافحة رسائل مزعجة') },
      { value: 'database', label: bi(locale, 'Dedicated database server', 'خادم قواعد بيانات مخصص') },
    ],
    [locale],
  )

  const wizardSteps = useMemo<WizardStep[]>(
    () => [
      {
        id: 'profile',
        title: bi(locale, 'Select profile', 'اختيار الملف'),
        description: bi(
          locale,
          'Choose the primary server profile defining which core services run on this node.',
          'اختر الملف الأساسي للخادم الذي يحدد الخدمات الرئيسية العاملة عليه.',
        ),
        content: (
          <div className="ds-form">
            <LiveFormNotice form={profileForm} />
            <Field label={bi(locale, 'Server role profile', 'ملف دور الخادم')} required>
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
        title: bi(locale, 'Optional roles', 'الأدوار الاختيارية'),
        description: bi(
          locale,
          'Enable optional workloads offered by this profile.',
          'فعّل أحمال العمل الاختيارية المتاحة لهذا الملف.',
        ),
        content: (
          <div className="space-y-3">
            {profileDefinition.optional.map((role) => (
              <Switch
                key={role}
                checked={optionalRoles.includes(role)}
                onCheckedChange={(checked) => toggleOptionalRole(role, checked)}
                label={role.toUpperCase()}
                description={bi(locale, `Allow ${role} service management on this node.`, `السماح بإدارة خدمة ${role} على هذه العقدة.`)}
              />
            ))}
          </div>
        ),
      },
      {
        id: 'review',
        title: bi(locale, 'Review & apply', 'المراجعة والتطبيق'),
        description: bi(
          locale,
          'Run a preflight check to inspect role transitions before applying.',
          'نفّذ فحصاً تمهيدياً لمراجعة تغييرات الأدوار قبل التطبيق.',
        ),
        content: (
          <div className="text-[14px] text-text-2">
            {bi(
              locale,
              'Applying a role profile reconciles service units and updates feature availability across hosting plans.',
              'يؤدي تطبيق ملف الدور إلى مزامنة وحدات الخدمات وتحديث الميزات المتاحة في باقات الاستضافة.',
            )}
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
        header: bi(locale, 'Service', 'الخدمة'),
        mobileRole: 'primary',
        sortValue: (row) => row.label,
        cell: (row) => <span className="font-medium">{row.label}</span>,
      },
      {
        id: 'unit',
        header: bi(locale, 'Systemd unit', 'وحدة النظام'),
        mobileRole: 'secondary',
        cell: (row) => <span className="font-mono text-[13px]"><Bdi>{row.unit}</Bdi></span>,
      },
      {
        id: 'state',
        header: bi(locale, 'Runtime state', 'حالة التشغيل'),
        mobileRole: 'metric',
        cell: (row) => (
          <StatusBadge
            tone={row.state === 'active' ? 'ok' : row.state === 'inactive' || row.state === 'failed' ? 'bad' : 'neutral'}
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
              label: bi(locale, 'Role profile wizard', 'معالج ملف الأدوار'),
              content: (
                <Wizard
                  steps={wizardSteps}
                  summaryItems={[
                    { label: bi(locale, 'Profile', 'الملف'), value: profileOptions.find((o) => o.value === profile)?.label ?? profile },
                    {
                      label: bi(locale, 'Optional roles', 'الأدوار الاختيارية'),
                      value: optionalRoles.length > 0 ? optionalRoles.map((role) => stateLabel(locale, role)).join(', ') : bi(locale, 'None', 'لا يوجد'),
                    },
                    { label: bi(locale, 'DNS daemon', 'خدمة DNS'), value: dnsServer === 'powerdns' ? <Bdi>PowerDNS</Bdi> : stateLabel(locale, dnsServer) },
                    { label: bi(locale, 'FTP daemon', 'خدمة FTP'), value: ftpServer === 'pure-ftpd' ? <Bdi>Pure-FTPd</Bdi> : stateLabel(locale, ftpServer) },
                  ]}
                  preflightKey={preflightKey}
                  submitDisabled={!canApply}
                  onPreflight={handlePreflight}
                  dryRunPlan={dryRunPlan}
                  jobProgress={jobProgress}
                  submitLabel={bi(locale, 'Apply role profile', 'تطبيق ملف الأدوار')}
                  onSubmit={handleSubmitProfile}
                  submitting={submittingProfile}
                />
              ),
            },
            {
              value: 'daemons',
              label: bi(locale, 'DNS & FTP daemons', 'خدمات DNS و FTP'),
              content: (
                <Card>
                  <CardHeader
                    title={bi(locale, 'DNS and FTP daemon selection', 'اختيار خدمات DNS و FTP')}
                    subtitle={bi(
                      locale,
                      'Select the active DNS and FTP server implementations or disable unused daemons.',
                      'اختر مزودي خدمتي DNS و FTP أو عطّل الخدمات غير المستخدمة.',
                    )}
                  />
                  <CardBody className="ds-form">
                    <LiveFormNotice form={daemonsForm} />
                    <Field label={bi(locale, 'DNS server daemon', 'خادم DNS')}>
                      {({ id }) => (
                        <Select
                          id={id}
                          value={dnsServer}
                          onValueChange={(v) => setDnsServer(v as 'powerdns' | 'disabled')}
                          options={[
                            { value: 'powerdns', label: 'PowerDNS' },
                            { value: 'disabled', label: bi(locale, 'Disabled', 'معطل') },
                          ]}
                        />
                      )}
                    </Field>

                    <Field label={bi(locale, 'FTP server daemon', 'خادم FTP')}>
                      {({ id }) => (
                        <Select
                          id={id}
                          value={ftpServer}
                          onValueChange={(v) => setFtpServer(v as 'pure-ftpd' | 'disabled')}
                          options={[
                            { value: 'pure-ftpd', label: 'Pure-FTPd' },
                            { value: 'disabled', label: bi(locale, 'Disabled', 'معطل') },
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
                      {bi(locale, 'Save daemon selection', 'حفظ اختيار الخدمات')}
                    </Button>
                  </CardFooter>
                </Card>
              ),
            },
            {
              value: 'services',
              label: bi(locale, 'Observed role services', 'الخدمات المرصودة'),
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
                  emptyTitle={bi(locale, 'No role service states available', 'لا توجد حالات خدمات متاحة')}
                  emptyDescription={bi(
                    locale,
                    'Host service unit state will appear when host observation is accessible.',
                    'ستظهر حالة وحدات الخدمات عندما تكون المراقبة متاحة على الخادم.',
                  )}
                />
              ),
            },
          ]}
        />
      )}
    </div>
  )
}
