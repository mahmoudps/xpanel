import { Save } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Form } from '../../../components/Form.tsx'
import { Card, CardBody, CardFooter, CardHeader } from '../../../components/Card.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveFormNotice } from '../../../components/LiveFormNotice.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { Skeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { ApiError, apiGet, apiPatch, apiPut } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatDateTime } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import type { DensityMode, LocaleCode, ThemeMode } from '../../../lib/types.ts'
import { buildBreadcrumbs, extractErrorMessage, type WorkspacePageProps } from './shared.tsx'
import './messages.ts'

interface PersonalPreferencesView {
  readonly state: 'default' | 'saved' | 'invalid'
  readonly locale: string | null
  readonly noticePosition: string
  readonly notifications: {
    readonly disk: boolean
    readonly bandwidth: boolean
    readonly announcements: boolean
  }
  readonly onboardingDismissed: boolean
  readonly timeZone: string | null
  readonly choices: {
    readonly locales: readonly string[]
    readonly positions: readonly string[]
    readonly timeZones: readonly string[]
  }
  readonly revision: string
  readonly updatedAt: string | null
}

interface AccountContactPreferencesView {
  readonly context: { readonly accountId: string }
  readonly preferences: { readonly contactEmail: string }
  readonly revision: string
}

function positionLabel(pos: string, locale: LocaleCode): string {
  switch (pos) {
    case 'top-right':
      return translate(locale, 'xpanelGeneral.preferences.topRight')
    case 'top-left':
      return translate(locale, 'xpanelGeneral.preferences.topLeft')
    case 'bottom-right':
      return translate(locale, 'xpanelGeneral.preferences.bottomRight')
    case 'bottom-left':
      return translate(locale, 'xpanelGeneral.preferences.bottomLeft')
    case 'center':
      return translate(locale, 'xpanelGeneral.preferences.center')
    default:
      return pos
  }
}

export function PreferencesPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const { theme, density, setTheme, setDensity, refreshSession } = useAuth()
  const { pushToast } = useToast()

  const { data, loading, error: personalError, reload: loadPreferences } = useLiveResource(async (signal) => {
    const personalRes = await apiGet<PersonalPreferencesView>('/api/auth/personal-preferences', { signal })
    try {
      const contactRes = await apiGet<AccountContactPreferencesView>('/api/account/preferences', { signal })
      return { personal: personalRes, contact: contactRes, contactFailure: null }
    } catch (err) {
      if (err instanceof DOMException && err.name === 'AbortError') throw err
      return { personal: personalRes, contact: null, contactFailure: err }
    }
  })
  const personal = data?.personal ?? null
  const contact = data?.contact ?? null
  const contactFailure = data?.contactFailure ?? null
  const contactForbidden = contactFailure instanceof ApiError && contactFailure.status === 403
  const loadError = personalError ? extractErrorMessage(personalError, locale) : null

  const savedPersonal = useMemo(
    () =>
      personal
        ? {
            noticePosition: personal.noticePosition,
            timeZone: personal.timeZone ?? 'local',
            notifyDisk: personal.notifications.disk,
            notifyBandwidth: personal.notifications.bandwidth,
            notifyAnnouncements: personal.notifications.announcements,
            onboardingDismissed: personal.onboardingDismissed,
            revision: personal.revision,
          }
        : null,
    [personal],
  )
  const personalForm = useLiveForm(savedPersonal, {
    noticePosition: 'bottom-right',
    timeZone: 'local',
    notifyDisk: true,
    notifyBandwidth: true,
    notifyAnnouncements: true,
    onboardingDismissed: false,
    revision: '',
  })
  const { noticePosition, timeZone, notifyDisk, notifyBandwidth, notifyAnnouncements, onboardingDismissed } = personalForm.values
  const setNoticePosition = (value: string) => personalForm.set('noticePosition', value)
  const setTimeZone = (value: string) => personalForm.set('timeZone', value)
  const setNotifyDisk = (value: boolean) => personalForm.set('notifyDisk', value)
  const setNotifyBandwidth = (value: boolean) => personalForm.set('notifyBandwidth', value)
  const setNotifyAnnouncements = (value: boolean) => personalForm.set('notifyAnnouncements', value)
  const setOnboardingDismissed = (value: boolean) => personalForm.set('onboardingDismissed', value)

  const savedContact = useMemo(
    () => (contact ? { contactEmail: contact.preferences.contactEmail, revision: contact.revision } : null),
    [contact],
  )
  const contactForm = useLiveForm(savedContact, { contactEmail: '', revision: '' })
  const { contactEmail } = contactForm.values
  const setContactEmail = (value: string) => contactForm.set('contactEmail', value)
  const [currentPassword, setCurrentPassword] = useState('')

  const [savingPersonal, setSavingPersonal] = useState(false)
  const [savingContact, setSavingContact] = useState(false)
  const [contactError, setContactError] = useState<string | null>(null)
  const shownContactError = contactError
    ?? (contactFailure && !contactForbidden ? extractErrorMessage(contactFailure, locale).message : null)

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)
  const breadcrumbs = useMemo(
    () => buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route),
    [surface, sectionTitle, pageTitle, page.route],
  )

  const handleSavePersonal = async () => {
    if (!personal || savingPersonal) return
    setSavingPersonal(true)
    try {
      await apiPut<PersonalPreferencesView>('/api/auth/personal-preferences', {
        locale: personal.locale,
        noticePosition,
        notifications: {
          disk: notifyDisk,
          bandwidth: notifyBandwidth,
          announcements: notifyAnnouncements,
        },
        onboardingDismissed,
        timeZone,
        expectedRevision: personalForm.values.revision,
      })
      personalForm.markSaved()
      await loadPreferences()
      // The save is confirmed above; a failed session refresh only delays the new values elsewhere in this tab.
      await refreshSession().catch(() => undefined)
      pushToast({
        title: translate(locale, 'xpanelGeneral.preferences.preferencesSaved'),
        tone: 'ok',
      })
    } catch (err) {
      const parsed = extractErrorMessage(err, locale)
      pushToast({
        title: translate(locale, 'xpanelGeneral.preferences.couldNotSavePreferences'),
        description: parsed.message,
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setSavingPersonal(false)
    }
  }

  const handleSaveContact = async (event: React.FormEvent) => {
    event.preventDefault()
    if (!contact || savingContact) return
    const nextEmail = contactEmail.trim()
    if (!nextEmail) {
      setContactError(translate(locale, 'xpanelGeneral.preferences.enterValidContactEmailAddress'))
      return
    }
    const emailChanged = nextEmail !== contact.preferences.contactEmail
    if (emailChanged && !currentPassword) {
      setContactError(translate(locale, 'xpanelGeneral.preferences.currentPasswordRequiredChangeContact'))
      return
    }

    setSavingContact(true)
    setContactError(null)
    try {
      const updated = await apiPatch<AccountContactPreferencesView>('/api/account/preferences', {
        contactEmail: nextEmail,
        expectedRevision: contactForm.values.revision,
        ...(emailChanged ? { currentPassword } : {}),
      }, { silentAuth: true })
      contactForm.markSaved()
      setCurrentPassword('')
      await loadPreferences()
      pushToast({
        title: translate(locale, 'xpanelGeneral.preferences.contactEmailUpdated'),
        description: updated.preferences.contactEmail,
        tone: 'ok',
      })
    } catch (err) {
      const parsed = extractErrorMessage(err, locale)
      setContactError(parsed.message)
      if (parsed.unknownOutcome) {
        pushToast({
          title: t('states.unknownOutcomeTitle'),
          description: parsed.message,
          tone: 'warn',
        })
      }
    } finally {
      setSavingContact(false)
    }
  }

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={personal ? <LiveReadState state="verified" /> : loadError ? <LiveReadState state="unavailable" /> : undefined}
        primaryAction={{
          label: savingPersonal ? t('common.saving') : t('common.save'),
          icon: <Save className="size-4" aria-hidden="true" />,
          disabled: loading || savingPersonal || !personal,
          onClick: () => { void handleSavePersonal() },
        }}
      />

      {loading && !personal ? (
        <div className="grid grid-cols-1 lg:grid-cols-2 gap-6" aria-busy="true">
          <Skeleton heightClass="h-72" />
          <Skeleton heightClass="h-72" />
        </div>
      ) : loadError && !personal ? (
        <ErrorState
          message={loadError.message}
          unknownOutcome={loadError.unknownOutcome}
          onRetry={loadPreferences}
        />
      ) : personal ? (
        <div className="grid grid-cols-1 lg:grid-cols-2 gap-6 items-start">
          <div className="space-y-6">
            <Card>
              <CardHeader
                title={translate(locale, 'xpanelGeneral.preferences.appearanceDensity')}
                subtitle={translate(locale, 'xpanelGeneral.preferences.storedImmediatelyWorkspace')}
              />
              <CardBody className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                <Field label={translate(locale, 'xpanelGeneral.preferences.colorTheme')}>
                  {({ id }) => (
                    <Select
                      id={id}
                      value={theme}
                      onValueChange={val => setTheme(val as ThemeMode)}
                      options={[
                        { value: 'light', label: t('shell.themeLight') },
                        { value: 'dark', label: t('shell.themeDark') },
                      ]}
                    />
                  )}
                </Field>

                <Field label={translate(locale, 'xpanelGeneral.preferences.tableControlDensity')}>
                  {({ id }) => (
                    <Select
                      id={id}
                      value={density}
                      onValueChange={val => setDensity(val as DensityMode)}
                      options={[
                        { value: 'comfortable', label: t('shell.densityComfortable') },
                        { value: 'compact', label: t('shell.densityCompact') },
                      ]}
                    />
                  )}
                </Field>
              </CardBody>
            </Card>

            <Card>
              <CardHeader
                title={translate(locale, 'xpanelGeneral.preferences.accountContactEmail')}
                subtitle={translate(locale, 'xpanelGeneral.preferences.usedAccountRecoveryNoticesAdministrative')}
                actions={
                  contactForbidden
                    ? <StatusBadge tone="warn" label={translate(locale, 'xpanelGeneral.preferences.ownerOnly')} />
                    : contact
                      ? <StatusBadge tone="ok" label={t('common.active')} />
                      : undefined
                }
              />
              {contactForbidden ? (
                <CardBody>
                  <p className="text-[14px] leading-[22px] text-text-2">
                    {translate(locale, 'xpanelGeneral.preferences.onlyAccountOwnerViewUpdate')}
                  </p>
                </CardBody>
              ) : (
                <Form onSubmit={(e) => { void handleSaveContact(e) }}>
                  <CardBody className="ds-form">
                    <LiveFormNotice form={contactForm} />
                    {contact && (
                      <div className="rounded-control border border-line bg-subtle px-3 py-2">
                        <span className="block text-[12px] leading-[18px] text-muted">
                          {translate(locale, 'xpanelGeneral.preferences.savedContactEmail')}
                        </span>
                        <span className="font-mono text-[14px] leading-[22px] text-text">
                          <Bdi>{contact.preferences.contactEmail}</Bdi>
                        </span>
                      </div>
                    )}

                    <div className="grid grid-cols-1 sm:grid-cols-2 gap-4 items-start">
                      <Field label={translate(locale, 'xpanelGeneral.preferences.contactEmail')} required>
                        {({ id }) => (
                          <Input
                            id={id}
                            type="email"
                            value={contactEmail}
                            onChange={e => setContactEmail(e.target.value)}
                            disabled={savingContact || !contact}
                            technicalLtr
                            autoComplete="email"
                          />
                        )}
                      </Field>

                      <Field
                        label={t('auth.currentPasswordLabel')}
                        required={Boolean(contact && contactEmail.trim() !== contact.preferences.contactEmail)}
                        hint={translate(locale, 'xpanelGeneral.preferences.requiredWhenChangingSavedContact')}
                      >
                        {({ id }) => (
                          <Input
                            id={id}
                            type="password"
                            value={currentPassword}
                            onChange={e => setCurrentPassword(e.target.value)}
                            disabled={savingContact || !contact}
                            allowPasswordToggle
                            autoComplete="current-password"
                          />
                        )}
                      </Field>
                    </div>

                    {shownContactError && <ErrorState failedAction={translate(locale, 'xpanelGeneral.preferences.updateContactEmail')} message={shownContactError} />}
                  </CardBody>
                  <CardFooter>
                    <Button
                      type="submit"
                      variant="primary"
                      loading={savingContact}
                      disabled={savingContact || !contact}
                    >
                      {translate(locale, 'xpanelGeneral.preferences.updateContactEmail')}
                    </Button>
                  </CardFooter>
                </Form>
              )}
            </Card>
          </div>

          <Card>
            <CardHeader
              title={translate(locale, 'xpanelGeneral.preferences.notificationsWorkspace')}
              actions={
                personal.updatedAt
                  ? <span className="text-[12px] leading-[18px] text-muted tabular-nums"><Bdi>{formatDateTime(personal.updatedAt, locale)}</Bdi></span>
                  : undefined
              }
            />
            <CardBody className="ds-form">
              <LiveFormNotice form={personalForm} />
              <Field label={translate(locale, 'xpanelGeneral.preferences.toastNotificationPosition')}>
                {({ id }) => (
                  <Select
                    id={id}
                    value={noticePosition}
                    onValueChange={setNoticePosition}
                    disabled={savingPersonal}
                    options={personal.choices.positions.map(pos => ({
                      value: pos,
                      label: positionLabel(pos, locale),
                    }))}
                  />
                )}
              </Field>

              <Field label={translate(locale, 'xpanelGeneral.preferences.timeZone')}>
                {({ id }) => (
                  <Select
                    id={id}
                    value={timeZone}
                    onValueChange={setTimeZone}
                    disabled={savingPersonal}
                    options={personal.choices.timeZones.map(tz => ({
                      value: tz,
                      label: tz === 'local' ? translate(locale, 'xpanelGeneral.preferences.browserLocalTime') : tz,
                    }))}
                  />
                )}
              </Field>

              <div className="pt-2 space-y-2 border-t border-line">
                <Switch
                  checked={notifyDisk}
                  onCheckedChange={setNotifyDisk}
                  disabled={savingPersonal}
                  label={translate(locale, 'xpanelGeneral.preferences.diskQuotaWarnings')}
                  description={translate(locale, 'xpanelGeneral.preferences.showAlertsWhenDiskUsage')}
                />
                <Switch
                  checked={notifyBandwidth}
                  onCheckedChange={setNotifyBandwidth}
                  disabled={savingPersonal}
                  label={translate(locale, 'xpanelGeneral.preferences.bandwidthWarnings')}
                  description={translate(locale, 'xpanelGeneral.preferences.showAlertsMonthlyBandwidthThresholds')}
                />
                <Switch
                  checked={notifyAnnouncements}
                  onCheckedChange={setNotifyAnnouncements}
                  disabled={savingPersonal}
                  label={translate(locale, 'xpanelGeneral.preferences.providerAnnouncements')}
                  description={translate(locale, 'xpanelGeneral.preferences.displayActiveMaintenanceServiceAnnouncements')}
                />
                <Switch
                  checked={onboardingDismissed}
                  onCheckedChange={setOnboardingDismissed}
                  disabled={savingPersonal}
                  label={translate(locale, 'xpanelGeneral.preferences.hideOnboardingChecklist')}
                />
              </div>
            </CardBody>
            <CardFooter>
              <Button
                variant="primary"
                loading={savingPersonal}
                disabled={savingPersonal}
                onClick={() => { void handleSavePersonal() }}
              >
                {t('common.save')}
              </Button>
            </CardFooter>
          </Card>
        </div>
      ) : null}
    </div>
  )
}

export default PreferencesPage
