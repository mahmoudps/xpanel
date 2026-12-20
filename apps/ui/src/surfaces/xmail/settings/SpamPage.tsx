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
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import { BoxTrapperPanel } from '../../BoxTrapper.tsx'
import {
  bi,
  formatApiError,
  SettingsLoadError,
  SettingsLoadingCard,
  useXmailPageMeta,
  type WorkspacePageProps,
} from './shared.tsx'

interface MailboxSpamFields {
  readonly inherit: boolean
  readonly enabled: boolean
  readonly addHeaderScore: number
  readonly spamBoxEnabled: boolean
  readonly autoDeleteScore: number | null
  readonly allowlist: readonly string[]
  readonly blocklist: readonly string[]
}

interface MailboxSpamView {
  readonly context: { readonly mailbox: string }
  readonly revision: string
  readonly inherited: {
    readonly source: 'account' | 'default'
    readonly enabled: boolean
    readonly addHeaderScore: number
    readonly spamBoxEnabled: boolean
    readonly autoDeleteFloor: number | null
  }
  readonly preferences: (MailboxSpamFields & { readonly updatedAt: string }) | null
  readonly effective: {
    readonly enabled: boolean
    readonly addHeaderScore: number
    readonly spamBoxEnabled: boolean
    readonly source: 'account' | 'mailbox'
  }
  readonly review: 'mailbox_metadata_binding_unverified' | null
  readonly capabilities: { readonly canSave: boolean; readonly mta: 'unverified'; readonly sieve: 'unverified' }
  readonly application: { readonly status: 'saved_only'; readonly applied: false }
}

const EXACT_EMAIL_RE = /^[a-z0-9.!#$%&'*+/=?^_`{|}~-]+@[a-z0-9](?:[a-z0-9.-]*[a-z0-9])?\.[a-z]{2,63}$/

export function SpamPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs } = useXmailPageMeta(props)
  const { pushToast } = useToast()
  const [activeTab, setActiveTab] = useState('policy')

  const { data: view, loading, error, reload: loadSpam } = useLiveResource((signal) =>
    apiGet<MailboxSpamView>('/api/webmail/spam-preferences', { signal }),
  )
  const loadError = error ? formatApiError(error, locale) : null

  const savedSpam = useMemo(() => {
    if (!view) return null
    const prefs = view.preferences
    return {
      inherit: prefs ? prefs.inherit : true,
      enabled: prefs ? prefs.enabled : view.inherited.enabled,
      addHeaderScore: String(prefs ? prefs.addHeaderScore : view.inherited.addHeaderScore),
      spamBoxEnabled: prefs ? prefs.spamBoxEnabled : view.inherited.spamBoxEnabled,
      autoDeleteScore: prefs && prefs.autoDeleteScore !== null ? String(prefs.autoDeleteScore) : '',
      allowlist: prefs ? [...prefs.allowlist] : ([] as string[]),
      blocklist: prefs ? [...prefs.blocklist] : ([] as string[]),
      revision: view.revision,
    }
  }, [view])
  const spamForm = useLiveForm(savedSpam, {
    inherit: true,
    enabled: true,
    addHeaderScore: '5',
    spamBoxEnabled: true,
    autoDeleteScore: '',
    allowlist: [] as string[],
    blocklist: [] as string[],
    revision: '',
  })
  const { inherit, enabled, addHeaderScore, spamBoxEnabled, autoDeleteScore, allowlist, blocklist } = spamForm.values
  const setInherit = (value: boolean) => spamForm.set('inherit', value)
  const setEnabled = (value: boolean) => spamForm.set('enabled', value)
  const setAddHeaderScore = (value: string) => spamForm.set('addHeaderScore', value)
  const setSpamBoxEnabled = (value: boolean) => spamForm.set('spamBoxEnabled', value)
  const setAutoDeleteScore = (value: string) => spamForm.set('autoDeleteScore', value)
  const setAllowlist = (update: (prev: string[]) => string[]) =>
    spamForm.setValues(current => ({ ...current, allowlist: update(current.allowlist) }))
  const setBlocklist = (update: (prev: string[]) => string[]) =>
    spamForm.setValues(current => ({ ...current, blocklist: update(current.blocklist) }))

  const [allowInput, setAllowInput] = useState('')
  const [blockInput, setBlockInput] = useState('')
  const [listError, setListError] = useState<string | null>(null)
  const [saveError, setSaveError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [saving, setSaving] = useState(false)

  const addAddress = (kind: 'allow' | 'block') => {
    setListError(null)
    const raw = (kind === 'allow' ? allowInput : blockInput).trim().toLowerCase()
    if (!raw || raw.includes('*') || raw.includes('?') || !EXACT_EMAIL_RE.test(raw)) {
      setListError(bi(locale, 'Enter an exact email address without wildcards.', 'أدخل عنوان بريد إلكتروني دقيقًا دون أحرف بدل.'))
      return
    }
    const targetList = kind === 'allow' ? allowlist : blocklist
    const otherList = kind === 'allow' ? blocklist : allowlist
    if (targetList.length >= 100) {
      setListError(bi(locale, 'Each list permits at most 100 exact addresses.', 'تسمح كل قائمة بـ 100 عنوان دقيق بحد أقصى.'))
      return
    }
    if (targetList.includes(raw)) {
      setListError(bi(locale, 'This address is already in the list.', 'هذا العنوان موجود بالفعل في القائمة.'))
      return
    }
    if (otherList.includes(raw)) {
      setListError(bi(locale, 'An address cannot appear in both allowlist and blocklist.', 'لا يمكن إضافة العنوان نفسه في قائمتي السماح والحظر معًا.'))
      return
    }
    if (kind === 'allow') {
      setAllowlist(prev => [...prev, raw])
      setAllowInput('')
    } else {
      setBlocklist(prev => [...prev, raw])
      setBlockInput('')
    }
  }

  const handleSave = async (e?: FormEvent) => {
    e?.preventDefault()
    if (saving || !view) return
    setSaveError(null)

    const parsedScore = Number(addHeaderScore.trim())
    if (!Number.isFinite(parsedScore) || parsedScore < 0 || parsedScore > 100) {
      setSaveError({
        message: bi(locale, 'Spam score threshold must be between 0 and 100.', 'يجب أن تكون عتبة نقاط البريد المزعج بين 0 و 100.'),
        unknownOutcome: false,
      })
      return
    }

    const trimmedDelete = autoDeleteScore.trim()
    let parsedAutoDelete: number | null = null
    if (trimmedDelete !== '') {
      parsedAutoDelete = Number(trimmedDelete)
      if (!Number.isInteger(parsedAutoDelete) || parsedAutoDelete < 1 || parsedAutoDelete > 50) {
        setSaveError({
          message: bi(locale, 'Auto-delete score must be a whole number from 1 to 50.', 'يجب أن تكون عتبة الحذف التلقائي عددًا صحيحًا بين 1 و 50.'),
          unknownOutcome: false,
        })
        return
      }
      if (view.inherited.autoDeleteFloor !== null && parsedAutoDelete < view.inherited.autoDeleteFloor) {
        setSaveError({
          message: bi(
            locale,
            `Auto-delete threshold cannot be below the account floor (${view.inherited.autoDeleteFloor}).`,
            `لا يمكن أن تقل عتبة الحذف التلقائي عن الحد الأدنى للحساب (${view.inherited.autoDeleteFloor}).`,
          ),
          unknownOutcome: false,
        })
        return
      }
    }

    setSaving(true)
    try {
      await apiPut<MailboxSpamView>('/api/webmail/spam-preferences', {
        inherit,
        enabled,
        addHeaderScore: parsedScore,
        spamBoxEnabled,
        autoDeleteScore: parsedAutoDelete,
        allowlist,
        blocklist,
        expectedRevision: spamForm.values.revision,
      })
      spamForm.markSaved()
      await loadSpam()
      pushToast({ title: bi(locale, 'Spam preferences saved', 'تم حفظ إعدادات البريد المزعج'), tone: 'ok' })
    } catch (err) {
      setSaveError(formatApiError(err, locale))
    } finally {
      setSaving(false)
    }
  }

  const stats = useMemo<StatItem[]>(() => {
    if (!view) return []
    return [
      {
        id: 'effective-status',
        label: bi(locale, 'Effective filter', 'المرشح الفعّال'),
        value: view.effective.enabled ? t('common.enabled') : t('common.disabled'),
        badge: {
          tone: view.effective.enabled ? 'ok' : 'neutral',
          label: view.effective.source === 'mailbox'
            ? bi(locale, 'Mailbox override', 'تخصيص الصندوق')
            : bi(locale, 'Account policy', 'سياسة الحساب'),
        },
      },
      {
        id: 'threshold',
        label: bi(locale, 'Spam header score', 'عتبة تصنيف المزعج'),
        value: formatNumber(view.effective.addHeaderScore, locale),
      },
      {
        id: 'spam-box',
        label: bi(locale, 'Spam folder routing', 'توجيه مجلد المزعج'),
        value: view.effective.spamBoxEnabled ? t('common.enabled') : t('common.disabled'),
      },
      {
        id: 'lists',
        label: bi(locale, 'Sender lists', 'قوائم المرسلين'),
        value: `${formatNumber(allowlist.length, locale)} / ${formatNumber(blocklist.length, locale)}`,
        helper: bi(locale, 'Allowlist / Blocklist', 'السماح / الحظر'),
      },
    ]
  }, [view, locale, t, allowlist.length, blocklist.length])

  const canSave = Boolean(view?.capabilities.canSave) && view?.review === null

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          view ? (
            <StatusBadge
              tone={view.review ? 'warn' : 'info'}
              label={
                view.review
                  ? bi(locale, 'Binding review required', 'مراجعة الربط مطلوبة')
                  : bi(locale, 'Policy saved (MTA unverified)', 'السياسة محفوظة (غير مؤكد على الخادم)')
              }
            />
          ) : undefined
        }
        primaryAction={activeTab !== 'policy' ? undefined : {
          label: saving ? t('common.saving') : t('common.save'),
          icon: <Save className="size-4" />,
          disabled: loading || Boolean(loadError) || saving || !canSave,
          onClick: () => {
            void handleSave()
          },
        }}
      />

      <Tabs
        value={activeTab}
        onValueChange={setActiveTab}
        items={[
          {
            value: 'policy',
            label: bi(locale, 'Spam filter', 'مرشح البريد المزعج'),
            content: loading ? (
              <SettingsLoadingCard rows={5} />
            ) : loadError ? (
              <SettingsLoadError error={loadError} onRetry={() => { void loadSpam() }} />
            ) : view ? (
              <div className="space-y-6">
                <StatStrip items={stats} />

                {view.review && (
                  <ErrorState
                    title={bi(locale, 'Mailbox binding review required', 'يلزم مراجعة ربط صندوق البريد')}
                    message={bi(
                      locale,
                      'Saved spam overrides belong to a prior mailbox lifecycle and are locked until reviewed by the account owner.',
                      'تخصيصات البريد المزعج المحفوظة تعود لدورة سابقة لصندوق البريد وهي مقفلة لحين مراجعة مالك الحساب.',
                    )}
                  />
                )}

                <LiveFormNotice form={spamForm} />
                {saveError && <ErrorState message={saveError.message} unknownOutcome={saveError.unknownOutcome} />}

                <Card>
                  <CardHeader
                    title={bi(locale, 'Threshold & routing policy', 'عتبة التصفية والتوجيه')}
                    subtitle={
                      view.inherited.autoDeleteFloor !== null
                        ? bi(
                            locale,
                            `Account auto-delete floor: ${view.inherited.autoDeleteFloor}`,
                            `الحد الأدنى للحذف التلقائي على الحساب: ${view.inherited.autoDeleteFloor}`,
                          )
                        : undefined
                    }
                  />
                  <CardBody>
                    <form className="ds-form" onSubmit={(e) => { void handleSave(e) }} noValidate>
                      <Switch
                        label={bi(locale, 'Inherit account spam policy', 'وراثة سياسة الحساب للبريد المزعج')}
                        description={bi(
                          locale,
                          'When enabled, score and Spam folder settings follow the hosting account defaults.',
                          'عند التفعيل، تتبع إعدادات النقاط ومجلد البريد المزعج إعدادات الحساب الافتراضية.',
                        )}
                        checked={inherit}
                        onCheckedChange={setInherit}
                        disabled={!canSave || saving}
                      />

                      <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                        <Switch
                          label={bi(locale, 'Enable mailbox spam filtering', 'تفعيل تصفية البريد المزعج للصندوق')}
                          checked={enabled}
                          onCheckedChange={setEnabled}
                          disabled={!canSave || saving || inherit}
                        />
                        <Switch
                          label={bi(locale, 'Deliver tagged spam to Spam folder', 'توجيه الرسائل المزعجة إلى مجلد Spam')}
                          checked={spamBoxEnabled}
                          onCheckedChange={setSpamBoxEnabled}
                          disabled={!canSave || saving || inherit}
                        />
                      </div>

                      <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                        <Field
                          label={bi(locale, 'Spam score threshold (0-100)', 'عتبة نقاط البريد المزعج (0-100)')}
                          hint={bi(locale, 'Standard threshold is 5. Lower values are stricter.', 'العتبة القياسية هي 5. القيم الأقل أكثر صرامة.')}
                        >
                          {({ id }) => (
                            <Input
                              id={id}
                              type="number"
                              min={0}
                              max={100}
                              step="0.5"
                              value={addHeaderScore}
                              onChange={e => setAddHeaderScore(e.target.value)}
                              disabled={!canSave || saving || inherit}
                              technicalLtr
                            />
                          )}
                        </Field>

                        <Field
                          label={bi(locale, 'Auto-delete score (1-50, optional)', 'عتبة الحذف التلقائي (1-50، اختياري)')}
                          hint={bi(locale, 'Leave blank to disable automatic deletion.', 'اتركه فارغًا لتعطيل الحذف التلقائي.')}
                        >
                          {({ id }) => (
                            <Input
                              id={id}
                              type="number"
                              min={view.inherited.autoDeleteFloor ?? 1}
                              max={50}
                              step={1}
                              value={autoDeleteScore}
                              onChange={e => setAutoDeleteScore(e.target.value)}
                              disabled={!canSave || saving}
                              technicalLtr
                              placeholder={bi(locale, 'Off', 'معطّل')}
                            />
                          )}
                        </Field>
                      </div>
                    </form>
                  </CardBody>
                </Card>

                {listError && <ErrorState message={listError} />}

                <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
                  <Card>
                    <CardHeader
                      title={bi(locale, 'Allowlist senders', 'قائمة المرسلين المسموح بهم')}
                      subtitle={bi(locale, 'Exact email addresses exempted from spam scoring.', 'عناوين بريد دقيقة مستثناة من تقييم البريد المزعج.')}
                    />
                    <CardBody>
                      <div className="space-y-4">
                        <div className="flex items-end gap-2">
                          <div className="flex-1">
                            <Field label={bi(locale, 'Add allowed email', 'إضافة بريد مسموح')}>
                              {({ id }) => (
                                <Input
                                  id={id}
                                  type="email"
                                  value={allowInput}
                                  onChange={e => setAllowInput(e.target.value)}
                                  placeholder="trusted@example.com"
                                  disabled={!canSave || saving}
                                  technicalLtr
                                />
                              )}
                            </Field>
                          </div>
                          <Button
                            variant="secondary"
                            leadingIcon={<Plus className="size-4" />}
                            disabled={!canSave || saving}
                            onClick={() => addAddress('allow')}
                          >
                            {t('common.add')}
                          </Button>
                        </div>

                        {allowlist.length === 0 ? (
                          <p className="text-[13px] leading-[20px] text-muted">
                            {bi(locale, 'No allowlisted senders configured.', 'لا توجد عناوين في قائمة السماح.')}
                          </p>
                        ) : (
                          <ul className="p-0 list-none divide-y divide-line">
                            {allowlist.map(addr => (
                              <li key={addr} className="flex items-center justify-between gap-2 py-2">
                                <Bdi className="font-mono text-[13px] leading-[20px] text-text">{addr}</Bdi>
                                <Button
                                  variant="ghost"
                                  size="sm"
                                  iconOnly
                                  aria-label={`${t('common.delete')} ${addr}`}
                                  disabled={!canSave || saving}
                                  onClick={() => setAllowlist(prev => prev.filter(item => item !== addr))}
                                >
                                  <Trash2 className="size-4 text-bad" aria-hidden="true" />
                                </Button>
                              </li>
                            ))}
                          </ul>
                        )}
                      </div>
                    </CardBody>
                  </Card>

                  <Card>
                    <CardHeader
                      title={bi(locale, 'Blocklist senders', 'قائمة المرسلين المحظورين')}
                      subtitle={bi(locale, 'Exact email addresses always flagged as spam.', 'عناوين بريد دقيقة تُصنّف دائمًا كبريد مزعج.')}
                    />
                    <CardBody>
                      <div className="space-y-4">
                        <div className="flex items-end gap-2">
                          <div className="flex-1">
                            <Field label={bi(locale, 'Add blocked email', 'إضافة بريد محظور')}>
                              {({ id }) => (
                                <Input
                                  id={id}
                                  type="email"
                                  value={blockInput}
                                  onChange={e => setBlockInput(e.target.value)}
                                  placeholder="spammer@example.com"
                                  disabled={!canSave || saving}
                                  technicalLtr
                                />
                              )}
                            </Field>
                          </div>
                          <Button
                            variant="secondary"
                            leadingIcon={<Plus className="size-4" />}
                            disabled={!canSave || saving}
                            onClick={() => addAddress('block')}
                          >
                            {t('common.add')}
                          </Button>
                        </div>

                        {blocklist.length === 0 ? (
                          <p className="text-[13px] leading-[20px] text-muted">
                            {bi(locale, 'No blocklisted senders configured.', 'لا توجد عناوين في قائمة الحظر.')}
                          </p>
                        ) : (
                          <ul className="p-0 list-none divide-y divide-line">
                            {blocklist.map(addr => (
                              <li key={addr} className="flex items-center justify-between gap-2 py-2">
                                <Bdi className="font-mono text-[13px] leading-[20px] text-text">{addr}</Bdi>
                                <Button
                                  variant="ghost"
                                  size="sm"
                                  iconOnly
                                  aria-label={`${t('common.delete')} ${addr}`}
                                  disabled={!canSave || saving}
                                  onClick={() => setBlocklist(prev => prev.filter(item => item !== addr))}
                                >
                                  <Trash2 className="size-4 text-bad" aria-hidden="true" />
                                </Button>
                              </li>
                            ))}
                          </ul>
                        )}
                      </div>
                    </CardBody>
                  </Card>
                </div>
              </div>
            ) : null,
          },
          {
            value: 'verification',
            label: bi(locale, 'Sender verification', 'التحقق من المرسلين'),
            content: <BoxTrapperPanel route="/api/webmail/boxtrapper" />,
          },
        ]}
      />
    </div>
  )
}
