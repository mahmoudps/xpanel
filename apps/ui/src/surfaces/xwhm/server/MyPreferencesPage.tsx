import { RefreshCw, Save, SlidersHorizontal } from 'lucide-react'
import { useMemo, useState } from 'react'
import {
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  ErrorState,
  Field,
  LiveFormNotice,
  LiveReadState,
  PageHeader,
  Select,
  Skeleton,
  useToast,
} from '../../../components/index.ts'
import { apiGet, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { useAdoptUiTheme } from '../../../themes/UiThemeShell.tsx'
import { DEFAULT_UI_THEME } from '../../../themes/registry.ts'
import { ExternalIdentitiesPanel, SecurityQuestionsPanel, TwoFactorPanel } from '../../SignInSecurity.tsx'
import { StatisticsLocksCard } from './StatisticsLocksCard.tsx'
import {
  bi,
  builtInThemeLabel,
  extractErrorInfo,
  formatTimestamp,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'

interface AdminPreferencesResponse {
  readonly state: string
  readonly preferences: {
    readonly language: 'en' | 'ar'
    readonly theme: 'light' | 'dark'
    readonly density: 'comfortable' | 'compact'
  }
  readonly updatedAt: string | null
  readonly revision: string
  readonly application?: string
}

interface UiPreferencesResponse {
  readonly uiTheme: string
  readonly stylesheet: string | null
  readonly choices?: readonly { readonly id: string; readonly label?: string }[]
  readonly state: string
  readonly updatedAt: string | null
  readonly revision: string
}

export default function MyPreferencesPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()
  const { me, setLanguage, setTheme, setDensity } = useAuth()
  const adoptUiTheme = useAdoptUiTheme()

  const { data, loading, error: loadError, reload: loadAll } = useLiveResource(async (signal) => {
    const [adminRes, uiRes] = await Promise.allSettled([
      apiGet<AdminPreferencesResponse>('/api/admin/preferences', { signal }),
      apiGet<UiPreferencesResponse>('/api/auth/ui-preferences', { signal }),
    ])
    if (adminRes.status === 'rejected') throw adminRes.reason
    return {
      prefsData: adminRes.value,
      uiPrefsData: uiRes.status === 'fulfilled' ? uiRes.value : null,
      uiPrefsFailure: uiRes.status === 'rejected' ? (uiRes.reason as unknown) : null,
    }
  })
  const prefsData = data?.prefsData ?? null
  const uiPrefsData = data?.uiPrefsData ?? null
  const error = loadError ? extractErrorInfo(loadError, locale) : null
  const uiPrefsError = data?.uiPrefsFailure ? extractErrorInfo(data.uiPrefsFailure, locale) : null

  const savedPrefs = useMemo(
    () => (prefsData ? { ...prefsData.preferences, revision: prefsData.revision } : null),
    [prefsData],
  )
  const prefsForm = useLiveForm(savedPrefs, {
    language: 'en' as 'en' | 'ar',
    theme: 'light' as 'light' | 'dark',
    density: 'comfortable' as 'comfortable' | 'compact',
    revision: '',
  })
  const { language, theme, density } = prefsForm.values
  const setPrefLanguage = (value: 'en' | 'ar') => prefsForm.set('language', value)
  const setPrefTheme = (value: 'light' | 'dark') => prefsForm.set('theme', value)
  const setPrefDensity = (value: 'comfortable' | 'compact') => prefsForm.set('density', value)

  const savedUiTheme = useMemo(
    () => (uiPrefsData ? { uiTheme: uiPrefsData.uiTheme, revision: uiPrefsData.revision } : null),
    [uiPrefsData],
  )
  const uiThemeForm = useLiveForm(savedUiTheme, { uiTheme: DEFAULT_UI_THEME, revision: '' })
  const { uiTheme } = uiThemeForm.values
  const setUiTheme = (value: string) => uiThemeForm.set('uiTheme', value)

  const [savingPrefs, setSavingPrefs] = useState(false)
  const [savingUiTheme, setSavingUiTheme] = useState(false)

  const handleSavePreferences = async () => {
    if (!prefsData) return
    setSavingPrefs(true)
    try {
      const res = await apiPut<AdminPreferencesResponse>('/api/admin/preferences', {
        language,
        theme,
        density,
        expectedRevision: prefsForm.values.revision,
      })
      prefsForm.markSaved()
      setLanguage(res.preferences.language)
      setTheme(res.preferences.theme)
      setDensity(res.preferences.density)
      await loadAll()
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Preferences saved', 'تم حفظ التفضيلات'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Failed to save preferences', 'تعذر حفظ التفضيلات'),
        description: parsed.message,
      })
    } finally {
      setSavingPrefs(false)
    }
  }

  const handleSaveUiTheme = async () => {
    if (!uiPrefsData) return
    setSavingUiTheme(true)
    try {
      const saved = await apiPut<UiPreferencesResponse>('/api/auth/ui-preferences', {
        uiTheme,
        expectedRevision: uiThemeForm.values.revision,
      })
      adoptUiTheme(saved)
      uiThemeForm.markSaved()
      await loadAll()
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Workspace skin preference saved', 'تم حفظ تفضيل مظهر الواجهة'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Failed to save workspace appearance', 'تعذر حفظ مظهر الواجهة'),
        description: parsed.message,
      })
    } finally {
      setSavingUiTheme(false)
    }
  }

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: bi(locale, 'Save preferences', 'حفظ التفضيلات'),
          icon: <Save className="size-4" />,
          onClick: () => void handleSavePreferences(),
          disabled: loading || savingPrefs || !prefsData,
        }}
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
        <Skeleton heightClass="h-56" />
      ) : error ? (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={() => void loadAll()}
        />
      ) : (
        <div data-ds-dashboard="true" className="grid grid-cols-1 lg:grid-cols-12 gap-6">
          <Card className="lg:col-span-7">
            <CardHeader
              title={bi(locale, 'Administrator workspace preferences', 'تفضيلات مساحة عمل المسؤول')}
              subtitle={bi(
                locale,
                `Last saved: ${formatTimestamp(prefsData?.updatedAt, locale)}`,
                `آخر حفظ: ${formatTimestamp(prefsData?.updatedAt, locale)}`,
              )}
              actions={<SlidersHorizontal className="size-4 text-text-2" />}
            />
            <CardBody className="ds-form">
              <LiveFormNotice form={prefsForm} />
              <Field label={bi(locale, 'Interface language', 'لغة الواجهة')}>
                {({ id }) => (
                  <Select
                    id={id}
                    value={language}
                    onValueChange={(v) => setPrefLanguage(v as 'en' | 'ar')}
                    options={[
                      { value: 'en', label: 'English (LTR)' },
                      { value: 'ar', label: 'العربية (RTL)' },
                    ]}
                  />
                )}
              </Field>

              <Field label={bi(locale, 'Color scheme', 'نمط الألوان')}>
                {({ id }) => (
                  <Select
                    id={id}
                    value={theme}
                    onValueChange={(v) => setPrefTheme(v as 'light' | 'dark')}
                    options={[
                      { value: 'light', label: bi(locale, 'Light', 'فاتح') },
                      { value: 'dark', label: bi(locale, 'Dark', 'داكن') },
                    ]}
                  />
                )}
              </Field>

              <Field label={bi(locale, 'Information density', 'كثافة العرض')}>
                {({ id }) => (
                  <Select
                    id={id}
                    value={density}
                    onValueChange={(v) => setPrefDensity(v as 'comfortable' | 'compact')}
                    options={[
                      { value: 'comfortable', label: bi(locale, 'Comfortable', 'مريح') },
                      { value: 'compact', label: bi(locale, 'Compact', 'مضغوط') },
                    ]}
                  />
                )}
              </Field>
            </CardBody>
            <CardFooter>
              <Button
                variant="primary"
                leadingIcon={<Save className="size-4" />}
                loading={savingPrefs}
                onClick={() => void handleSavePreferences()}
              >
                {bi(locale, 'Save preferences', 'حفظ التفضيلات')}
              </Button>
            </CardFooter>
          </Card>

          {uiPrefsData ? (
            <Card className="lg:col-span-5">
              <CardHeader
                title={bi(locale, 'Shell presentation variant', 'نمط عرض الغلاف')}
                subtitle={bi(
                  locale,
                  `Last saved: ${formatTimestamp(uiPrefsData.updatedAt, locale)}`,
                  `آخر حفظ: ${formatTimestamp(uiPrefsData.updatedAt, locale)}`,
                )}
              />
              <CardBody className="ds-form">
                <LiveFormNotice form={uiThemeForm} />
                <Field label={bi(locale, 'Interface preset', 'النمط المختار')}>
                  {({ id }) => (
                    <Select
                      id={id}
                      value={uiTheme}
                      onValueChange={setUiTheme}
                      options={(uiPrefsData.choices?.length
                        ? uiPrefsData.choices
                        : [{ id: uiTheme, label: uiTheme }]
                      ).map((c) => ({ value: c.id, label: c.label ?? builtInThemeLabel(c.id, locale) }))}
                    />
                  )}
                </Field>
              </CardBody>
              <CardFooter>
                <Button
                  variant="secondary"
                  leadingIcon={<Save className="size-4" />}
                  loading={savingUiTheme}
                  onClick={() => void handleSaveUiTheme()}
                >
                  {bi(locale, 'Save shell preset', 'حفظ نمط الغلاف')}
                </Button>
              </CardFooter>
            </Card>
          ) : uiPrefsError ? (
            <ErrorState
              className="lg:col-span-5"
              tone="warn"
              title={t('states.partialDataTitle')}
              message={uiPrefsError.message}
              unknownOutcome={uiPrefsError.unknownOutcome}
              onRetry={() => void loadAll()}
            />
          ) : null}
        </div>
      )}

      {me?.principal.kind === 'reseller' && <StatisticsLocksCard />}
      {me && !me.impersonation && (
        <>
          <TwoFactorPanel />
          <ExternalIdentitiesPanel hideWhenUnavailable />
          <SecurityQuestionsPanel totpEnabled={me.totpEnabled} />
        </>
      )}
    </div>
  )
}
