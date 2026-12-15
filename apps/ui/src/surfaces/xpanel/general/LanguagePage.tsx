import { Check, Languages, Save } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardFooter, CardHeader } from '../../../components/Card.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { Skeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPut } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { isSupportedLocale, useI18n } from '../../../lib/i18n.tsx'
import type { LocaleCode } from '../../../lib/types.ts'
import { bi, buildBreadcrumbs, extractErrorMessage, type WorkspacePageProps } from './shared.tsx'

interface PersonalPreferencesView {
  readonly state: 'default' | 'saved' | 'invalid'
  readonly locale: string | null
  readonly inheritedLocale: string | null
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

const AUTO_VALUE = '__auto__'

export function LanguagePage({ surface, section, page }: WorkspacePageProps) {
  const { locale, dir, offeredLocales, setLocale, t, tPage, tSection } = useI18n()
  const { principal, refreshSession } = useAuth()
  const { pushToast } = useToast()

  const [prefs, setPrefs] = useState<PersonalPreferencesView | null>(null)
  const [selectedLocale, setSelectedLocale] = useState<string>(locale)
  const [loading, setLoading] = useState(true)
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)
  const breadcrumbs = useMemo(
    () => buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route),
    [surface, sectionTitle, pageTitle, page.route],
  )

  const loadLanguagePrefs = useCallback(async (signal?: AbortSignal) => {
    setLoading(true)
    setError(null)
    try {
      const res = await apiGet<PersonalPreferencesView>('/api/auth/personal-preferences', { signal })
      if (signal?.aborted) return
      setPrefs(res)
      setSelectedLocale(res.locale ?? AUTO_VALUE)
    } catch (err) {
      if (err instanceof DOMException && err.name === 'AbortError') return
      setError(extractErrorMessage(err, locale))
    } finally {
      if (!signal?.aborted) setLoading(false)
    }
  }, [locale])

  useEffect(() => {
    const controller = new AbortController()
    void loadLanguagePrefs(controller.signal)
    return () => controller.abort()
  }, [loadLanguagePrefs])

  const applyAndSaveLocale = async (nextChoice: string) => {
    if (!prefs || saving) return
    const nextRemoteLocale = nextChoice === AUTO_VALUE ? null : nextChoice
    setSaving(true)
    try {
      const updated = await apiPut<PersonalPreferencesView>('/api/auth/personal-preferences', {
        locale: nextRemoteLocale,
        noticePosition: prefs.noticePosition,
        notifications: prefs.notifications,
        onboardingDismissed: prefs.onboardingDismissed,
        ...(prefs.timeZone !== null ? { timeZone: prefs.timeZone } : {}),
        expectedRevision: prefs.revision,
      })
      setPrefs(updated)
      setSelectedLocale(updated.locale ?? AUTO_VALUE)

      if (isSupportedLocale(nextRemoteLocale)) {
        setLocale(nextRemoteLocale, true)
      } else {
        const navLang = window.navigator.language?.split('-')[0]?.toLowerCase()
        const resolved: LocaleCode = isSupportedLocale(navLang) ? navLang : 'en'
        setLocale(resolved, false)
      }
      await refreshSession().catch(() => undefined)

      const targetLang: LocaleCode = isSupportedLocale(nextRemoteLocale) ? nextRemoteLocale : locale
      pushToast({
        title: bi(targetLang, 'Language updated', 'تم تحديث اللغة'),
        tone: 'ok',
      })
    } catch (err) {
      const parsed = extractErrorMessage(err, locale)
      pushToast({
        title: bi(locale, 'Could not update language', 'تعذر تحديث اللغة'),
        description: parsed.message,
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setSaving(false)
    }
  }

  const languageOptions = useMemo(() => {
    const allowed = prefs?.choices.locales ?? offeredLocales.map(o => o.tag)
    const items = allowed.map((tag) => {
      const meta = offeredLocales.find(item => item.tag === tag)
      return {
        value: tag,
        label: meta ? `${meta.nativeName} (${meta.name})` : tag.toUpperCase(),
      }
    })
    return [
      { value: AUTO_VALUE, label: bi(locale, 'Browser / Server default', 'افتراضي المتصفح / الخادم') },
      ...items,
    ]
  }, [locale, offeredLocales, prefs?.choices.locales])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={prefs ? <LiveReadState state="verified" /> : error ? <LiveReadState state="unavailable" /> : undefined}
        primaryAction={{
          label: saving ? t('common.saving') : t('common.save'),
          icon: <Save className="size-4" aria-hidden="true" />,
          disabled: loading || saving || !prefs,
          onClick: () => { void applyAndSaveLocale(selectedLocale) },
        }}
      />

      {loading && !prefs ? (
        <div className="grid grid-cols-1 lg:grid-cols-2 gap-6" aria-busy="true">
          <Skeleton heightClass="h-64" />
          <Skeleton heightClass="h-64" />
        </div>
      ) : error && !prefs ? (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={() => { void loadLanguagePrefs() }}
        />
      ) : prefs ? (
        <div className="grid grid-cols-1 lg:grid-cols-2 gap-6 items-start">
          <Card>
            <CardHeader
              title={bi(locale, 'Interface language', 'لغة الواجهة')}
              subtitle={bi(locale, 'Switches interface copy, typography, and RTL/LTR layout direction.', 'تبديل نصوص الواجهة والخطوط واتجاه العرض RTL/LTR.')}
              actions={<Languages className="size-5 text-accent" aria-hidden="true" />}
            />
            <CardBody className="space-y-5">
              <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
                {offeredLocales.map((entry) => {
                  const isActive = selectedLocale === entry.tag || (selectedLocale === AUTO_VALUE && locale === entry.tag)
                  const isSelected = selectedLocale === entry.tag
                  return (
                    <button
                      key={entry.tag}
                      type="button"
                      disabled={saving}
                      onClick={() => {
                        setSelectedLocale(entry.tag)
                        void applyAndSaveLocale(entry.tag)
                      }}
                      className={`text-start rounded-card border p-4 cursor-pointer transition-colors ${
                        isSelected
                          ? 'border-accent bg-accent-soft'
                          : 'border-line bg-subtle hover:border-line-strong'
                      }`}
                    >
                      <div className="flex items-center justify-between gap-2">
                        <span className="text-[16px] leading-[24px] font-semibold text-text">
                          {entry.nativeName}
                        </span>
                        {isSelected && <Check className="size-4 text-accent shrink-0" aria-hidden="true" />}
                      </div>
                      <p className="m-0 mt-1 text-[13px] leading-[20px] text-muted">
                        {entry.name} · <Bdi>{entry.dir.toUpperCase()}</Bdi>
                        {isActive && !isSelected ? ` · ${bi(locale, 'Active', 'نشط')}` : ''}
                      </p>
                    </button>
                  )
                })}
              </div>

              <Field
                label={bi(locale, 'Saved preference', 'التفضيل المحفوظ')}
                hint={
                  prefs.inheritedLocale
                    ? bi(locale, `Inherited account language: ${prefs.inheritedLocale.toUpperCase()}`, `اللغة الموروثة من الحساب: ${prefs.inheritedLocale.toUpperCase()}`)
                    : undefined
                }
              >
                {({ id }) => (
                  <Select
                    id={id}
                    value={selectedLocale}
                    onValueChange={setSelectedLocale}
                    disabled={saving}
                    options={languageOptions}
                  />
                )}
              </Field>
            </CardBody>
            <CardFooter>
              <Button
                variant="primary"
                loading={saving}
                disabled={saving}
                onClick={() => { void applyAndSaveLocale(selectedLocale) }}
              >
                {t('common.save')}
              </Button>
            </CardFooter>
          </Card>

          <Card>
            <CardHeader
              title={bi(locale, 'Direction & technical formatting', 'اتجاه العرض وتنسيق القيم التقنية')}
              actions={
                <StatusBadge
                  tone="info"
                  label={dir === 'rtl' ? 'RTL (العربية)' : 'LTR (English)'}
                />
              }
            />
            <CardBody className="space-y-4">
              <p className="m-0 text-[14px] leading-[22px] text-text-2">
                {bi(
                  locale,
                  'Numeric counters, dates, and quotas always render with ASCII 0-9 digits. Domains, usernames, and paths remain isolated in LTR reading order.',
                  'تُعرض الأرقام والتواريخ والحصص دائماً بأرقام إنجليزية (0-9). كما تبقى النطاقات وأسماء المستخدمين والمسارات معزولة باتجاه LTR للحفاظ على وضوحها.',
                )}
              </p>
              <dl className="grid grid-cols-1 sm:grid-cols-2 gap-4 m-0 pt-2 border-t border-line">
                <div>
                  <dt className="text-[12px] leading-[18px] text-muted">{bi(locale, 'Active direction', 'الاتجاه النشط')}</dt>
                  <dd className="m-0 mt-1 font-mono text-[14px] leading-[22px] text-text">
                    <Bdi>{dir.toUpperCase()}</Bdi>
                  </dd>
                </div>
                <div>
                  <dt className="text-[12px] leading-[18px] text-muted">{bi(locale, 'Digits format', 'صيغة الأرقام')}</dt>
                  <dd className="m-0 mt-1 font-mono text-[14px] leading-[22px] text-text tabular-nums">
                    <Bdi>{formatNumber(1234567890, locale)}</Bdi>
                  </dd>
                </div>
                <div>
                  <dt className="text-[12px] leading-[18px] text-muted">{bi(locale, 'Account username', 'اسم المستخدم')}</dt>
                  <dd className="m-0 mt-1 font-mono text-[14px] leading-[22px] text-text">
                    <Bdi>{principal?.username ?? '—'}</Bdi>
                  </dd>
                </div>
                <div>
                  <dt className="text-[12px] leading-[18px] text-muted">{bi(locale, 'Updated at', 'آخر تحديث')}</dt>
                  <dd className="m-0 mt-1 text-[13px] leading-[20px] text-text-2 tabular-nums">
                    {prefs.updatedAt ? <Bdi>{formatDateTime(prefs.updatedAt, locale)}</Bdi> : '—'}
                  </dd>
                </div>
              </dl>
            </CardBody>
          </Card>
        </div>
      ) : null}
    </div>
  )
}

export default LanguagePage
