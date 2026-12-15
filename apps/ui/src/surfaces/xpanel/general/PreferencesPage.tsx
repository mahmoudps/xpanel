import { Save } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardFooter, CardHeader } from '../../../components/Card.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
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
import { useI18n } from '../../../lib/i18n.tsx'
import type { DensityMode, LocaleCode, ThemeMode } from '../../../lib/types.ts'
import { bi, buildBreadcrumbs, extractErrorMessage, type WorkspacePageProps } from './shared.tsx'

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
      return bi(locale, 'Top right', 'أعلى اليمين')
    case 'top-left':
      return bi(locale, 'Top left', 'أعلى اليسار')
    case 'bottom-right':
      return bi(locale, 'Bottom right', 'أسفل اليمين')
    case 'bottom-left':
      return bi(locale, 'Bottom left', 'أسفل اليسار')
    case 'center':
      return bi(locale, 'Center', 'المنتصف')
    default:
      return pos
  }
}

export function PreferencesPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const { theme, density, setTheme, setDensity, refreshSession } = useAuth()
  const { pushToast } = useToast()

  const [personal, setPersonal] = useState<PersonalPreferencesView | null>(null)
  const [noticePosition, setNoticePosition] = useState('bottom-right')
  const [timeZone, setTimeZone] = useState<string>('local')
  const [notifyDisk, setNotifyDisk] = useState(true)
  const [notifyBandwidth, setNotifyBandwidth] = useState(true)
  const [notifyAnnouncements, setNotifyAnnouncements] = useState(true)
  const [onboardingDismissed, setOnboardingDismissed] = useState(false)

  const [contact, setContact] = useState<AccountContactPreferencesView | null>(null)
  const [contactForbidden, setContactForbidden] = useState(false)
  const [contactEmail, setContactEmail] = useState('')
  const [currentPassword, setCurrentPassword] = useState('')

  const [loading, setLoading] = useState(true)
  const [savingPersonal, setSavingPersonal] = useState(false)
  const [savingContact, setSavingContact] = useState(false)
  const [loadError, setLoadError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [contactError, setContactError] = useState<string | null>(null)

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)
  const breadcrumbs = useMemo(
    () => buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route),
    [surface, sectionTitle, pageTitle, page.route],
  )

  const loadPreferences = useCallback(async (signal?: AbortSignal) => {
    setLoading(true)
    setLoadError(null)
    setContactForbidden(false)
    try {
      const personalRes = await apiGet<PersonalPreferencesView>('/api/auth/personal-preferences', { signal })
      if (signal?.aborted) return
      setPersonal(personalRes)
      setNoticePosition(personalRes.noticePosition)
      setTimeZone(personalRes.timeZone ?? 'local')
      setNotifyDisk(personalRes.notifications.disk)
      setNotifyBandwidth(personalRes.notifications.bandwidth)
      setNotifyAnnouncements(personalRes.notifications.announcements)
      setOnboardingDismissed(personalRes.onboardingDismissed)

      try {
        const contactRes = await apiGet<AccountContactPreferencesView>('/api/account/preferences', { signal })
        if (!signal?.aborted) {
          setContact(contactRes)
          setContactEmail(contactRes.preferences.contactEmail)
        }
      } catch (err) {
        if (err instanceof DOMException && err.name === 'AbortError') return
        if (err instanceof ApiError && err.status === 403) {
          setContactForbidden(true)
        } else {
          setContactError(extractErrorMessage(err, locale).message)
        }
      }
    } catch (err) {
      if (err instanceof DOMException && err.name === 'AbortError') return
      setLoadError(extractErrorMessage(err, locale))
    } finally {
      if (!signal?.aborted) setLoading(false)
    }
  }, [locale])

  useEffect(() => {
    const controller = new AbortController()
    void loadPreferences(controller.signal)
    return () => controller.abort()
  }, [loadPreferences])

  const handleSavePersonal = async () => {
    if (!personal || savingPersonal) return
    setSavingPersonal(true)
    try {
      const updated = await apiPut<PersonalPreferencesView>('/api/auth/personal-preferences', {
        locale: personal.locale,
        noticePosition,
        notifications: {
          disk: notifyDisk,
          bandwidth: notifyBandwidth,
          announcements: notifyAnnouncements,
        },
        onboardingDismissed,
        timeZone,
        expectedRevision: personal.revision,
      })
      setPersonal(updated)
      await refreshSession().catch(() => undefined)
      pushToast({
        title: bi(locale, 'Preferences saved', 'تم حفظ التفضيلات'),
        tone: 'ok',
      })
    } catch (err) {
      const parsed = extractErrorMessage(err, locale)
      pushToast({
        title: bi(locale, 'Could not save preferences', 'تعذر حفظ التفضيلات'),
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
      setContactError(bi(locale, 'Enter a valid contact email address.', 'أدخل بريد تواصل إلكترونياً صالحاً.'))
      return
    }
    const emailChanged = nextEmail !== contact.preferences.contactEmail
    if (emailChanged && !currentPassword) {
      setContactError(bi(locale, 'Current password is required to change the contact email.', 'كلمة المرور الحالية مطلوبة لتغيير بريد التواصل.'))
      return
    }

    setSavingContact(true)
    setContactError(null)
    try {
      const updated = await apiPatch<AccountContactPreferencesView>('/api/account/preferences', {
        contactEmail: nextEmail,
        expectedRevision: contact.revision,
        ...(emailChanged ? { currentPassword } : {}),
      })
      setContact(updated)
      setContactEmail(updated.preferences.contactEmail)
      setCurrentPassword('')
      pushToast({
        title: bi(locale, 'Contact email updated', 'تم تحديث بريد التواصل'),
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
          onRetry={() => { void loadPreferences() }}
        />
      ) : personal ? (
        <div className="grid grid-cols-1 lg:grid-cols-2 gap-6 items-start">
          <div className="space-y-6">
            <Card>
              <CardHeader
                title={bi(locale, 'Appearance & density', 'المظهر وكثافة العرض')}
                subtitle={bi(locale, 'Stored immediately for this workspace.', 'يُحفظ مباشرة في هذه الواجهة.')}
              />
              <CardBody className="ds-form">
                <Field label={bi(locale, 'Color theme', 'سمة الألوان')}>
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

                <Field label={bi(locale, 'Table & control density', 'كثافة الجداول والعناصر')}>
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
                title={bi(locale, 'Notifications & workspace', 'الإشعارات وإعدادات العرض')}
                actions={
                  personal.updatedAt
                    ? <span className="text-[12px] leading-[18px] text-muted tabular-nums"><Bdi>{formatDateTime(personal.updatedAt, locale)}</Bdi></span>
                    : undefined
                }
              />
              <CardBody className="ds-form">
                <Field label={bi(locale, 'Toast notification position', 'موضع الإشعارات')}>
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

                <Field label={bi(locale, 'Time zone', 'المنطقة الزمنية')}>
                  {({ id }) => (
                    <Select
                      id={id}
                      value={timeZone}
                      onValueChange={setTimeZone}
                      disabled={savingPersonal}
                      options={personal.choices.timeZones.map(tz => ({
                        value: tz,
                        label: tz === 'local' ? bi(locale, 'Browser local time', 'الوقت المحلي للمتصفح') : tz,
                      }))}
                    />
                  )}
                </Field>

                <div className="pt-2 space-y-2 border-t border-line">
                  <Switch
                    checked={notifyDisk}
                    onCheckedChange={setNotifyDisk}
                    disabled={savingPersonal}
                    label={bi(locale, 'Disk quota warnings', 'تنبيهات مساحة القرص')}
                    description={bi(locale, 'Show alerts when disk usage approaches your plan limit.', 'عرض تنبيه عند اقتراب استخدام القرص من حد الخطة.')}
                  />
                  <Switch
                    checked={notifyBandwidth}
                    onCheckedChange={setNotifyBandwidth}
                    disabled={savingPersonal}
                    label={bi(locale, 'Bandwidth warnings', 'تنبيهات نقل البيانات')}
                    description={bi(locale, 'Show alerts for monthly bandwidth thresholds.', 'عرض تنبيهات عند بلوغ حدود نقل البيانات الشهرية.')}
                  />
                  <Switch
                    checked={notifyAnnouncements}
                    onCheckedChange={setNotifyAnnouncements}
                    disabled={savingPersonal}
                    label={bi(locale, 'Provider announcements', 'إعلانات المزوّد')}
                    description={bi(locale, 'Display active maintenance and service announcements on Home.', 'عرض إعلانات الصيانة والخدمة النشطة في الصفحة الرئيسية.')}
                  />
                  <Switch
                    checked={onboardingDismissed}
                    onCheckedChange={setOnboardingDismissed}
                    disabled={savingPersonal}
                    label={bi(locale, 'Hide onboarding checklist', 'إخفاء قائمة البدء السريع')}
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

          <Card>
            <CardHeader
              title={bi(locale, 'Account contact email', 'البريد الإلكتروني للتواصل')}
              subtitle={bi(locale, 'Used for account recovery notices and administrative alerts.', 'يُستخدم لإشعارات الاسترداد والتنبيهات الإدارية للحساب.')}
              actions={
                contactForbidden
                  ? <StatusBadge tone="warn" label={bi(locale, 'Owner only', 'للمالك فقط')} />
                  : contact
                    ? <StatusBadge tone="ok" label={t('common.active')} />
                    : undefined
              }
            />
            {contactForbidden ? (
              <CardBody>
                <p className="m-0 text-[14px] leading-[22px] text-text-2">
                  {bi(locale, 'Only the account owner can view or update the account contact email.', 'مالك الحساب فقط يمكنه عرض أو تعديل البريد الإلكتروني للتواصل.')}
                </p>
              </CardBody>
            ) : (
              <form onSubmit={(e) => { void handleSaveContact(e) }} noValidate>
                <CardBody className="ds-form">
                  {contact && (
                    <div className="rounded-control border border-line bg-subtle px-3 py-2">
                      <span className="block text-[12px] leading-[18px] text-muted">
                        {bi(locale, 'Saved contact email', 'البريد المحفوظ حالياً')}
                      </span>
                      <span className="font-mono text-[14px] leading-[22px] text-text">
                        <Bdi>{contact.preferences.contactEmail}</Bdi>
                      </span>
                    </div>
                  )}

                  <Field label={bi(locale, 'Contact email', 'بريد التواصل')} required>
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
                    hint={bi(locale, 'Required when changing the saved contact email.', 'مطلوبة عند تغيير البريد المحفوظ.')}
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

                  {contactError && <ErrorState message={contactError} />}
                </CardBody>
                <CardFooter>
                  <Button
                    type="submit"
                    variant="primary"
                    loading={savingContact}
                    disabled={savingContact || !contact}
                  >
                    {bi(locale, 'Update contact email', 'تحديث بريد التواصل')}
                  </Button>
                </CardFooter>
              </form>
            )}
          </Card>
        </div>
      ) : null}
    </div>
  )
}

export default PreferencesPage
