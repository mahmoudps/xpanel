import { Plus, Save, Trash2 } from 'lucide-react'
import { useMemo, useState, type FormEvent } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveFormNotice } from '../../../components/LiveFormNotice.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import type { DensityMode, LocaleCode, ThemeMode } from '../../../lib/types.ts'
import {
  bi,
  formatApiError,
  SettingsLoadError,
  SettingsLoadingCard,
  useXmailPageMeta,
  type WorkspacePageProps,
} from './shared.tsx'

type PageSizeOption = 25 | 50 | 100
type DateFormatOption = 'utc' | 'local'
type PlusFolderMode = 'off' | 'create' | 'existing'

interface MailboxPreferencesView {
  readonly context: { readonly mailbox: string }
  readonly preferences: {
    readonly mailbox: string
    readonly density: DensityMode
    readonly messagesPerPage: PageSizeOption
    readonly replyIdentityId: string | null
    readonly dateFormat: DateFormatOption
    readonly updatedAt: string
  } | null
  readonly revision: string
  readonly identities: readonly { readonly id: string; readonly displayName: string; readonly email: string }[]
  readonly plusAddressing: {
    readonly state: 'supported' | 'not-supported' | 'unknown'
    readonly delimiter: string | null
  }
}

interface MailboxSettingsView {
  readonly context: { readonly mailbox: string }
  readonly settings: {
    readonly addresses: readonly string[]
    readonly loginAlerts: boolean
    readonly alertKnownRanges: boolean
    readonly plusFolders: PlusFolderMode
  }
  readonly senderAvailable: boolean
}

const NOTIFY_EMAIL_RE = /^[^\s@<>,;]{1,64}@[a-z0-9](?:[a-z0-9.-]{0,251}[a-z0-9])?$/

export function PreferencesPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs } = useXmailPageMeta(props)
  const { theme, density, setTheme, setDensity, setLanguage } = useAuth()
  const { pushToast } = useToast()

  const { data, loading, error, stale, reload: loadPreferences } = useLiveResource(async (signal) => {
    const [prefsRes, settingsRes] = await Promise.allSettled([
      apiGet<MailboxPreferencesView>('/api/webmail/preferences', { signal }),
      apiGet<MailboxSettingsView>('/api/webmail/mailbox-settings', { signal }),
    ])
    if (prefsRes.status === 'rejected') throw prefsRes.reason
    return { prefs: prefsRes.value, settings: settingsRes }
  })
  const prefsView = data?.prefs ?? null
  const settingsView = data?.settings.status === 'fulfilled' ? data.settings.value : null
  const settingsError = data?.settings.status === 'rejected' ? formatApiError(data.settings.reason, locale) : null
  const loadError = error ? formatApiError(error, locale) : null

  const [selectedTheme, setSelectedTheme] = useState<ThemeMode>(theme)
  const [selectedLocale, setSelectedLocale] = useState<LocaleCode>(locale)

  const savedPrefs = useMemo(() => {
    if (!data) return null
    const prefs = data.prefs.preferences
    const settings = data.settings.status === 'fulfilled' ? data.settings.value.settings : null
    return {
      density: prefs ? prefs.density : density,
      messagesPerPage: prefs ? prefs.messagesPerPage : (25 as PageSizeOption),
      replyIdentityId: prefs ? (prefs.replyIdentityId ?? 'none') : 'none',
      dateFormat: prefs ? prefs.dateFormat : ('local' as DateFormatOption),
      plusFolders: settings ? settings.plusFolders : ('off' as PlusFolderMode),
      loginAlerts: settings ? settings.loginAlerts : false,
      alertKnownRanges: settings ? settings.alertKnownRanges : false,
      notifyAddresses: settings ? [...settings.addresses] : ([] as string[]),
      revision: data.prefs.revision,
    }
  }, [data, density])
  const prefsForm = useLiveForm(savedPrefs, {
    density,
    messagesPerPage: 25 as PageSizeOption,
    replyIdentityId: 'none',
    dateFormat: 'local' as DateFormatOption,
    plusFolders: 'off' as PlusFolderMode,
    loginAlerts: false,
    alertKnownRanges: false,
    notifyAddresses: [] as string[],
    revision: '',
  })
  const {
    density: selectedDensity,
    messagesPerPage,
    replyIdentityId,
    dateFormat,
    plusFolders,
    loginAlerts,
    alertKnownRanges,
    notifyAddresses,
  } = prefsForm.values
  const setSelectedDensity = (value: DensityMode) => prefsForm.set('density', value)
  const setMessagesPerPage = (value: PageSizeOption) => prefsForm.set('messagesPerPage', value)
  const setReplyIdentityId = (value: string) => prefsForm.set('replyIdentityId', value)
  const setDateFormat = (value: DateFormatOption) => prefsForm.set('dateFormat', value)
  const setPlusFolders = (value: PlusFolderMode) => prefsForm.set('plusFolders', value)
  const setLoginAlerts = (value: boolean) => prefsForm.set('loginAlerts', value)
  const setAlertKnownRanges = (value: boolean) => prefsForm.set('alertKnownRanges', value)
  const setNotifyAddresses = (update: (prev: string[]) => string[]) =>
    prefsForm.setValues(current => ({ ...current, notifyAddresses: update(current.notifyAddresses) }))
  const [newNotifyAddress, setNewNotifyAddress] = useState('')
  const [notifyError, setNotifyError] = useState<string | null>(null)

  const [saving, setSaving] = useState(false)
  const [saveError, setSaveError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)

  const addNotifyAddress = () => {
    setNotifyError(null)
    const normalized = newNotifyAddress.trim().toLowerCase()
    if (!NOTIFY_EMAIL_RE.test(normalized)) {
      setNotifyError(bi(locale, 'Enter a valid notification email address.', 'أدخل عنوان بريد إلكتروني صالحًا للإشعارات.'))
      return
    }
    if (notifyAddresses.includes(normalized)) {
      setNotifyError(bi(locale, 'This notification address is already listed.', 'عنوان الإشعار هذا مضاف بالفعل.'))
      return
    }
    if (notifyAddresses.length >= 5) {
      setNotifyError(bi(locale, 'At most 5 notification addresses are allowed.', 'الحد الأقصى هو 5 عناوين إشعارات.'))
      return
    }
    setNotifyAddresses(prev => [...prev, normalized])
    setNewNotifyAddress('')
  }

  const handleSave = async (e?: FormEvent) => {
    e?.preventDefault()
    if (saving || !prefsView || stale || prefsForm.changedUnderneath) return
    if (newNotifyAddress.trim()) {
      setNotifyError(bi(locale, 'Add or clear the address before saving.', 'أضف العنوان أو امسحه قبل الحفظ.'))
      document.getElementById('mail-notification-address')?.focus()
      return
    }
    setSaving(true)
    setSaveError(null)
    try {
      await apiPut<MailboxPreferencesView>('/api/webmail/preferences', {
        density: selectedDensity,
        messagesPerPage,
        replyIdentityId: replyIdentityId === 'none' ? null : replyIdentityId,
        dateFormat,
        expectedRevision: prefsForm.values.revision,
      })

      if (settingsView) {
        await apiPut<MailboxSettingsView>('/api/webmail/mailbox-settings', {
          addresses: notifyAddresses,
          loginAlerts,
          alertKnownRanges,
          plusFolders,
        })
      }

      prefsForm.markSaved()
      await loadPreferences()
      if (selectedTheme !== theme) setTheme(selectedTheme)
      if (selectedLocale !== locale) setLanguage(selectedLocale)
      if (selectedDensity !== density) setDensity(selectedDensity)

      pushToast({ title: bi(locale, 'Preferences saved', 'تم حفظ التفضيلات'), tone: 'ok' })
    } catch (err) {
      setSaveError(formatApiError(err, locale))
    } finally {
      setSaving(false)
    }
  }

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          prefsView && !stale && !loading && !loadError ? (
            <StatusBadge tone="ok" label={bi(locale, 'Applies immediately', 'يُطبّق فورًا')} />
          ) : undefined
        }
        primaryAction={{
          label: saving ? t('common.saving') : t('common.save'),
          icon: <Save className="size-4" />,
          disabled: loading || Boolean(loadError) || stale || prefsForm.changedUnderneath || saving,
          onClick: () => {
            void handleSave()
          },
        }}
      />

      {loading ? (
        <SettingsLoadingCard rows={6} />
      ) : loadError ? (
        <SettingsLoadError error={loadError} onRetry={() => { void loadPreferences() }} />
      ) : prefsView ? (
        <form className="space-y-6" onSubmit={(e) => { void handleSave(e) }} noValidate>
          {stale && <ErrorState tone="warn" message={t('states.stale')} onRetry={loadPreferences} />}
          <LiveFormNotice form={prefsForm} />
          {saveError && <ErrorState message={saveError.message} unknownOutcome={saveError.unknownOutcome} />}

          <Card>
            <CardHeader
              title={bi(locale, 'Interface & reading preferences', 'تفضيلات الواجهة والقراءة')}
              subtitle={bi(locale, 'Appearance, density, pagination, and default reply identity.', 'المظهر والكثافة والترقيم وهوية الرد الافتراضية.')}
            />
            <CardBody>
              <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4">
                <Field label={bi(locale, 'Theme', 'المظهر')}>
                  {({ id }) => (
                    <Select
                      id={id}
                      value={selectedTheme}
                      onValueChange={val => setSelectedTheme(val as ThemeMode)}
                      disabled={saving}
                      options={[
                        { value: 'light', label: t('shell.themeLight') },
                        { value: 'dark', label: t('shell.themeDark') },
                      ]}
                    />
                  )}
                </Field>

                <Field label={bi(locale, 'Language', 'اللغة')}>
                  {({ id }) => (
                    <Select
                      id={id}
                      value={selectedLocale}
                      onValueChange={val => setSelectedLocale(val as LocaleCode)}
                      disabled={saving}
                      options={[
                        { value: 'en', label: 'English' },
                        { value: 'ar', label: 'العربية' },
                      ]}
                    />
                  )}
                </Field>

                <Field label={bi(locale, 'Layout density', 'كثافة العرض')}>
                  {({ id }) => (
                    <Select
                      id={id}
                      value={selectedDensity}
                      onValueChange={val => setSelectedDensity(val as DensityMode)}
                      disabled={saving}
                      options={[
                        { value: 'comfortable', label: t('shell.densityComfortable') },
                        { value: 'compact', label: t('shell.densityCompact') },
                      ]}
                    />
                  )}
                </Field>

                <Field label={bi(locale, 'Messages per page', 'الرسائل في الصفحة')}>
                  {({ id }) => (
                    <Select
                      id={id}
                      value={String(messagesPerPage)}
                      onValueChange={val => setMessagesPerPage(Number(val) as PageSizeOption)}
                      disabled={saving}
                      options={[
                        { value: '25', label: '25' },
                        { value: '50', label: '50' },
                        { value: '100', label: '100' },
                      ]}
                    />
                  )}
                </Field>

                <Field label={bi(locale, 'Timestamp display', 'عرض الوقت والتاريخ')}>
                  {({ id }) => (
                    <Select
                      id={id}
                      value={dateFormat}
                      onValueChange={val => setDateFormat(val as DateFormatOption)}
                      disabled={saving}
                      options={[
                        { value: 'local', label: bi(locale, 'Browser local time', 'التوقيت المحلي للمتصفح') },
                        { value: 'utc', label: 'UTC' },
                      ]}
                    />
                  )}
                </Field>

                <Field label={bi(locale, 'Default reply identity', 'هوية الرد الافتراضية')}>
                  {({ id }) => (
                    <Select
                      id={id}
                      value={replyIdentityId}
                      onValueChange={setReplyIdentityId}
                      disabled={saving}
                      options={[
                        { value: 'none', label: bi(locale, 'Mailbox default', 'الافتراضي للصندوق') },
                        ...prefsView.identities.map(ident => ({
                          value: ident.id,
                          label: `${ident.displayName} <${ident.email}>`,
                        })),
                      ]}
                    />
                  )}
                </Field>
              </div>
            </CardBody>
          </Card>

          {settingsError && (
            <ErrorState
              tone="warn"
              title={t('states.partialDataTitle')}
              message={settingsError.message}
              unknownOutcome={settingsError.unknownOutcome}
              hostGated={settingsError.hostGated}
              onRetry={loadPreferences}
            />
          )}
          {settingsView && (
            <Card>
              <CardHeader
                title={bi(locale, 'Plus addressing & sign-in alerts', 'العنونة الفرعية (+) وتنبيهات الدخول')}
                actions={
                  <StatusBadge
                    tone={prefsView.plusAddressing.state === 'supported' ? 'ok' : 'neutral'}
                    label={
                      prefsView.plusAddressing.state === 'supported'
                        ? bi(
                            locale,
                            `Delimiter: ${prefsView.plusAddressing.delimiter ?? '+'}`,
                            `الفاصل: ${prefsView.plusAddressing.delimiter ?? '+'}`,
                          )
                        : bi(locale, 'Delimiter unavailable', 'الفاصل غير متاح')
                    }
                  />
                }
              />
              <CardBody>
                <div className="ds-form">
                  <Field
                    label={bi(locale, 'Plus-addressed folder routing', 'توجيه مجلدات العنونة الفرعية (+)')}
                    hint={bi(
                      locale,
                      'Controls how messages sent to user+folder@domain are filed.',
                      'يتحكم في فرز الرسائل المرسلة إلى user+folder@domain.',
                    )}
                  >
                    {({ id }) => (
                      <Select
                        id={id}
                        value={plusFolders}
                        onValueChange={val => setPlusFolders(val as PlusFolderMode)}
                        disabled={saving}
                        options={[
                          { value: 'off', label: bi(locale, 'Deliver to Inbox (off)', 'التسليم إلى الوارد (معطّل)') },
                          { value: 'existing', label: bi(locale, 'File into existing folder only', 'النقل لمجلد موجود فقط') },
                          { value: 'create', label: bi(locale, 'Automatically create folder if missing', 'إنشاء المجلد تلقائيًا عند الحاجة') },
                        ]}
                      />
                    )}
                  </Field>

                  <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                    <Switch
                      label={bi(locale, 'Send sign-in alerts', 'إرسال تنبيهات تسجيل الدخول')}
                      description={bi(
                        locale,
                        'Notify listed email addresses when a new IP signs into this mailbox.',
                        'إشعار العناوين المسجلة عند تسجيل الدخول من عنوان IP جديد.',
                      )}
                      checked={loginAlerts}
                      onCheckedChange={setLoginAlerts}
                      disabled={saving}
                    />
                    <Switch
                      label={bi(locale, 'Alert on known network ranges too', 'التنبيه ضمن نطاقات الشبكة المعروفة أيضًا')}
                      checked={alertKnownRanges}
                      onCheckedChange={setAlertKnownRanges}
                      disabled={saving || !loginAlerts}
                    />
                  </div>

                  <div className="space-y-3 pt-2 border-t border-line">
                    <div className="flex flex-wrap items-end gap-2">
                      <div className="min-w-0 grow basis-56">
                        <Field id="mail-notification-address" error={notifyError ?? undefined}
                          label={bi(locale, 'Notification email addresses (up to 5)', 'عناوين إشعارات الدخول (حتى 5)')}>
                          {({ id, invalid, describedBy }) => (
                            <Input
                              id={id}
                              aria-invalid={invalid || undefined}
                              aria-describedby={describedBy}
                              type="email"
                              value={newNotifyAddress}
                              onChange={event => {
                                setNotifyError(null)
                                setNewNotifyAddress(event.target.value)
                              }}
                              onKeyDown={event => {
                                if (event.key === 'Enter' && !event.nativeEvent.isComposing) {
                                  event.preventDefault()
                                  addNotifyAddress()
                                }
                              }}
                              placeholder="alerts@example.com"
                              technicalLtr
                              disabled={saving}
                            />
                          )}
                        </Field>
                      </div>
                      <Button variant="secondary" leadingIcon={<Plus className="size-4" />} onClick={addNotifyAddress} disabled={saving}>
                        {t('common.add')}
                      </Button>
                    </div>

                    {notifyAddresses.length > 0 && (
                      <ul className="p-0 list-none divide-y divide-line">
                        {notifyAddresses.map(addr => (
                          <li key={addr} className="flex items-center justify-between gap-2 py-2">
                            <Bdi className="min-w-0 grow wrap-anywhere font-mono text-[13px] leading-(--ds-lh-13) text-text">{addr}</Bdi>
                            <Button
                              variant="ghost"
                              size="sm"
                              iconOnly
                              disabled={saving}
                              aria-label={`${t('common.delete')} ${addr}`}
                              onClick={() => setNotifyAddresses(prev => prev.filter(item => item !== addr))}
                            >
                              <Trash2 className="size-4 text-bad" aria-hidden="true" />
                            </Button>
                          </li>
                        ))}
                      </ul>
                    )}
                  </div>
                </div>
              </CardBody>
            </Card>
          )}
        </form>
      ) : null}
    </div>
  )
}
