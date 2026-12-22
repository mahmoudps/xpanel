import { Plus, Save, Trash2 } from 'lucide-react'
import { useMemo, useState, type FormEvent } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Form } from '../../../components/Form.tsx'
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
  formatApiError,
  SettingsLoadError,
  SettingsLoadingCard,
  useXmailPageMeta,
  type WorkspacePageProps,
} from './shared.tsx'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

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
      setListError(translate(locale, 'xmailSettings.spam.enterExactEmailAddressWithout'))
      return
    }
    const targetList = kind === 'allow' ? allowlist : blocklist
    const otherList = kind === 'allow' ? blocklist : allowlist
    if (targetList.length >= 100) {
      setListError(translate(locale, 'xmailSettings.spam.eachListPermitsMost100'))
      return
    }
    if (targetList.includes(raw)) {
      setListError(translate(locale, 'xmailSettings.spam.addressAlreadyList'))
      return
    }
    if (otherList.includes(raw)) {
      setListError(translate(locale, 'xmailSettings.spam.addressCannotAppearBothAllowlist'))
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
        message: translate(locale, 'xmailSettings.spam.spamScoreThresholdMustBetween'),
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
          message: translate(locale, 'xmailSettings.spam.autodeleteScoreMustWholeNumber'),
          unknownOutcome: false,
        })
        return
      }
      if (view.inherited.autoDeleteFloor !== null && parsedAutoDelete < view.inherited.autoDeleteFloor) {
        setSaveError({
          message: translate(locale, 'xmailSettings.spam.autodeleteThresholdCannotBelowAccount', { autoDeleteFloor: view.inherited.autoDeleteFloor }),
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
      pushToast({ title: translate(locale, 'xmailSettings.spam.spamPreferencesSaved'), tone: 'ok' })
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
        label: translate(locale, 'xmailSettings.spam.effectiveFilter'),
        value: view.effective.enabled ? t('common.enabled') : t('common.disabled'),
        badge: {
          tone: view.effective.enabled ? 'ok' : 'neutral',
          label: view.effective.source === 'mailbox'
            ? translate(locale, 'xmailSettings.spam.mailboxOverride')
            : translate(locale, 'xmailSettings.spam.accountPolicy'),
        },
      },
      {
        id: 'threshold',
        label: translate(locale, 'xmailSettings.spam.spamHeaderScore'),
        value: formatNumber(view.effective.addHeaderScore, locale),
      },
      {
        id: 'spam-box',
        label: translate(locale, 'xmailSettings.spam.spamFolderRouting'),
        value: view.effective.spamBoxEnabled ? t('common.enabled') : t('common.disabled'),
      },
      {
        id: 'lists',
        label: translate(locale, 'xmailSettings.spam.senderLists'),
        value: `${formatNumber(allowlist.length, locale)} / ${formatNumber(blocklist.length, locale)}`,
        helper: translate(locale, 'xmailSettings.spam.allowlistBlocklist'),
      },
    ]
  }, [view, locale, t, allowlist.length, blocklist.length])

  const canSave = Boolean(view?.capabilities.canSave)

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          view ? (
            <StatusBadge tone="info" label={translate(locale, 'xmailSettings.spam.policySavedMtaUnverified')} />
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
            label: translate(locale, 'xmailSettings.spam.spamFilter'),
            content: loading ? (
              <SettingsLoadingCard rows={5} />
            ) : loadError ? (
              <SettingsLoadError error={loadError} onRetry={() => { void loadSpam() }} />
            ) : view ? (
              <div className="space-y-6">
                <StatStrip items={stats} />

                <LiveFormNotice form={spamForm} />
                {saveError && <ErrorState failedAction={t('common.save')} message={saveError.message} unknownOutcome={saveError.unknownOutcome} />}

                <Card>
                  <CardHeader
                    title={translate(locale, 'xmailSettings.spam.thresholdRoutingPolicy')}
                    subtitle={
                      view.inherited.autoDeleteFloor !== null
                        ? translate(locale, 'xmailSettings.spam.accountAutodeleteFloorAutodeletefloor', { autoDeleteFloor: view.inherited.autoDeleteFloor })
                        : undefined
                    }
                  />
                  <CardBody>
                    <Form className="ds-form" onSubmit={(e) => { void handleSave(e) }}>
                      <Switch
                        label={translate(locale, 'xmailSettings.spam.inheritAccountSpamPolicy')}
                        description={translate(locale, 'xmailSettings.spam.whenEnabledScoreSpamFolder')}
                        checked={inherit}
                        onCheckedChange={setInherit}
                        disabled={!canSave || saving}
                      />

                      <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                        <Switch
                          label={translate(locale, 'xmailSettings.spam.enableMailboxSpamFiltering')}
                          checked={enabled}
                          onCheckedChange={setEnabled}
                          disabled={!canSave || saving || inherit}
                        />
                        <Switch
                          label={translate(locale, 'xmailSettings.spam.deliverTaggedSpamSpamFolder')}
                          checked={spamBoxEnabled}
                          onCheckedChange={setSpamBoxEnabled}
                          disabled={!canSave || saving || inherit}
                        />
                      </div>

                      <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                        <Field
                          label={translate(locale, 'xmailSettings.spam.spamScoreThreshold0100')}
                          hint={translate(locale, 'xmailSettings.spam.standardThreshold5LowerValues')}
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
                          label={translate(locale, 'xmailSettings.spam.autodeleteScore150Optional')}
                          hint={translate(locale, 'xmailSettings.spam.leaveBlankDisableAutomaticDeletion')}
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
                              placeholder={translate(locale, 'xmailSettings.spam.off')}
                            />
                          )}
                        </Field>
                      </div>
                    </Form>
                  </CardBody>
                </Card>

                {listError && <ErrorState message={listError} />}

                <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
                  <Card>
                    <CardHeader
                      title={translate(locale, 'xmailSettings.spam.allowlistSenders')}
                      subtitle={translate(locale, 'xmailSettings.spam.exactEmailAddressesExemptedSpam')}
                    />
                    <CardBody>
                      <div className="space-y-4">
                        <div className="flex items-end gap-2">
                          <div className="flex-1">
                            <Field label={translate(locale, 'xmailSettings.spam.addAllowedEmail')}>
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
                            {translate(locale, 'xmailSettings.spam.noAllowlistedSendersConfigured')}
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
                      title={translate(locale, 'xmailSettings.spam.blocklistSenders')}
                      subtitle={translate(locale, 'xmailSettings.spam.exactEmailAddressesAlwaysFlagged')}
                    />
                    <CardBody>
                      <div className="space-y-4">
                        <div className="flex items-end gap-2">
                          <div className="flex-1">
                            <Field label={translate(locale, 'xmailSettings.spam.addBlockedEmail')}>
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
                            {translate(locale, 'xmailSettings.spam.noBlocklistedSendersConfigured')}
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
            label: translate(locale, 'xmailSettings.spam.senderVerification'),
            content: <BoxTrapperPanel route="/api/webmail/boxtrapper" />,
          },
        ]}
      />
    </div>
  )
}
