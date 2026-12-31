import { Check, RefreshCw, ShieldAlert } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { EmptyState } from '../../../components/EmptyState.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveFormNotice } from '../../../components/LiveFormNotice.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { formatDateTime } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { BoxTrapperPanel } from '../../BoxTrapper.tsx'
import {
  ApplicationBadge,
  EmailPageShell,
  getErrorDetail,
  LtrCode,
} from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'
import './messages.ts'

interface SpamSettingsState {
  readonly enabled: boolean
  readonly rewriteSubjectScore: number
  readonly addHeaderScore: number
  readonly greylistScore: number
  readonly rejectScore: number
  readonly spamBoxEnabled: boolean
  readonly autoDeleteSpam: boolean
  readonly autoDeleteScore: number
  readonly allowlist: readonly string[]
  readonly blocklist: readonly string[]
  readonly updatedAt: string | null
}

interface MailboxSpamToolRow {
  readonly mailbox: string
  readonly preference: 'none' | 'saved' | 'review'
  readonly native: string
  readonly effects: {
    readonly allowlist: boolean
    readonly filtering: boolean
    readonly score: boolean
    readonly blocklist: boolean
    readonly spamBox: boolean
    readonly autoDelete: boolean
  } | null
}

interface MailToolsView {
  readonly host: string
  readonly observedAt: string | null
  readonly engine: { readonly engine: string | null; readonly wiring: string } | null
  readonly mailboxes: readonly MailboxSpamToolRow[]
  readonly compositeRevision: string
  readonly capabilities: { readonly learning: boolean }
}

interface GreylistDomainRow {
  readonly domain: string
  readonly enabled: boolean
}

interface GreylistingView {
  readonly revision: string
  readonly state: string
  readonly engine: string | null
  readonly domains: readonly GreylistDomainRow[]
}

interface GreylistFormValues {
  readonly revision: string
  readonly domains: GreylistDomainRow[]
}

function spamPolicyFormValues(s: SpamSettingsState) {
  return {
    enabled: s.enabled,
    spamBoxEnabled: s.spamBoxEnabled,
    autoDeleteSpam: s.autoDeleteSpam,
    addHeaderScore: String(s.addHeaderScore),
    rewriteSubjectScore: String(s.rewriteSubjectScore),
    greylistScore: String(s.greylistScore),
    rejectScore: String(s.rejectScore),
    autoDeleteScore: String(s.autoDeleteScore),
    allowlistText: s.allowlist.join('\n'),
    blocklistText: s.blocklist.join('\n'),
  }
}

function greylistFormValues(view: GreylistingView): GreylistFormValues {
  return { revision: view.revision, domains: [...view.domains] }
}

/** Sender verification of one of the account's mailboxes. */
function MailboxVerification() {
  const { t } = useI18n()
  const { data, error, reload } = useLiveResource(signal =>
    apiGet<{ mailboxes: { mailbox: string; enabled: boolean }[] }>('/api/mail/boxtrapper', { signal }))
  const [chosen, setChosen] = useState('')
  if (!data) {
    return error
      ? <ErrorState message={getErrorDetail(error, t('states.errorDefaultBody')).message} onRetry={() => void reload()} />
      : <TableSkeleton rows={4} columns={2} />
  }
  const mailbox = data.mailboxes.find(item => item.mailbox === chosen)?.mailbox
    ?? (data.mailboxes.find(item => item.enabled) ?? data.mailboxes[0])?.mailbox
  if (!mailbox) {
    return <EmptyState title={t('xpanelEmail.spamFilters.accountHasNoMailbox')} />
  }
  return (
    <div className="space-y-6">
      <Field label={t('xpanelEmail.common.mailbox')} className="max-w-md">
        {({ id }) => (
          <Select
            id={id}
            value={mailbox}
            onValueChange={setChosen}
            options={data.mailboxes.map(item => ({
              value: item.mailbox,
              label: item.enabled ? `${item.mailbox} (${t('common.enabled')})` : item.mailbox,
            }))}
          />
        )}
      </Field>
      <BoxTrapperPanel key={mailbox} route={`/api/mail/boxtrapper/${encodeURIComponent(mailbox)}`} />
    </div>
  )
}

export function SpamFiltersPage(props: WorkspacePageProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()

  const [activeTab, setActiveTab] = useState('policy')
  const [saving, setSaving] = useState(false)

  const { data, loading, error: loadError, reload: loadAll } = useLiveResource(async (signal) => {
    const [spamRes, toolsRes, greyRes] = await Promise.allSettled([
      apiGet<{ settings: SpamSettingsState }>('/api/mail/spam-settings', { signal }),
      apiGet<MailToolsView>('/api/account/mailx/mail-tools', { signal }),
      apiGet<GreylistingView>('/api/account/mailx/greylisting', { signal }),
    ])
    if (spamRes.status === 'rejected') throw spamRes.reason
    return {
      settings: spamRes.value.settings,
      toolsView: toolsRes.status === 'fulfilled' ? toolsRes.value : null,
      toolsFailure: toolsRes.status === 'rejected' ? (toolsRes.reason as unknown) : null,
      greylisting: greyRes.status === 'fulfilled' ? greyRes.value : null,
      greylistFailure: greyRes.status === 'rejected' ? (greyRes.reason as unknown) : null,
    }
  }, { topics: ['state', 'job'] })
  const error = useMemo(
    () => (loadError ? getErrorDetail(loadError, t('states.errorDefaultBody')) : null),
    [loadError, t],
  )
  const partFailure = (reason: unknown) => {
    if (!reason) return null
    const detail = getErrorDetail(reason, t('states.errorDefaultBody'))
    return (
      <ErrorState
        tone="warn"
        title={t('states.partialDataTitle')}
        message={detail.message}
        unknownOutcome={detail.unknownOutcome}
        onRetry={loadAll}
      />
    )
  }

  // /api/mail/spam-settings state
  const savedPolicy = useMemo(() => (data ? spamPolicyFormValues(data.settings) : null), [data])
  const policyForm = useLiveForm(savedPolicy, {
    enabled: true,
    spamBoxEnabled: true,
    autoDeleteSpam: false,
    addHeaderScore: '6.0',
    rewriteSubjectScore: '100',
    greylistScore: '4.0',
    rejectScore: '15.0',
    autoDeleteScore: '12.0',
    allowlistText: '',
    blocklistText: '',
  })
  const {
    enabled,
    spamBoxEnabled,
    autoDeleteSpam,
    addHeaderScore,
    rewriteSubjectScore,
    greylistScore,
    rejectScore,
    autoDeleteScore,
    allowlistText,
    blocklistText,
  } = policyForm.values
  const setEnabled = (value: boolean) => policyForm.set('enabled', value)
  const setSpamBoxEnabled = (value: boolean) => policyForm.set('spamBoxEnabled', value)
  const setAutoDeleteSpam = (value: boolean) => policyForm.set('autoDeleteSpam', value)
  const setAddHeaderScore = (value: string) => policyForm.set('addHeaderScore', value)
  const setRewriteSubjectScore = (value: string) => policyForm.set('rewriteSubjectScore', value)
  const setGreylistScore = (value: string) => policyForm.set('greylistScore', value)
  const setRejectScore = (value: string) => policyForm.set('rejectScore', value)
  const setAutoDeleteScore = (value: string) => policyForm.set('autoDeleteScore', value)
  const setAllowlistText = (value: string) => policyForm.set('allowlistText', value)
  const setBlocklistText = (value: string) => policyForm.set('blocklistText', value)
  const updatedAt = data?.settings.updatedAt ?? null

  // /api/account/mailx/mail-tools state
  const toolsView = data?.toolsView ?? null
  const [trainingMailbox, setTrainingMailbox] = useState<string | null>(null)

  // /api/account/mailx/greylisting state
  const savedGreylist = useMemo(
    () => (data?.greylisting ? greylistFormValues(data.greylisting) : null),
    [data],
  )
  const greylistForm = useLiveForm<GreylistFormValues>(savedGreylist, { revision: '', domains: [] })
  const { revision: greylistRev, domains: greylistDomains } = greylistForm.values
  const setGreylistDomains = (update: (prev: GreylistDomainRow[]) => GreylistDomainRow[]) =>
    greylistForm.setValues(current => ({ ...current, domains: update(current.domains) }))
  const greylistState = data?.greylisting?.state ?? 'not-saved'

  const handleSavePolicy = async () => {
    if (saving) return
    setSaving(true)
    try {
      const parseEntries = (text: string) =>
        text
          .split(/[\n,;]+/)
          .map(s => s.trim().toLowerCase())
          .filter(Boolean)

      const res = await apiPut<{ settings: SpamSettingsState }>('/api/mail/spam-settings', {
        enabled,
        spamBoxEnabled,
        autoDeleteSpam,
        addHeaderScore: Number(addHeaderScore),
        rewriteSubjectScore: Number(rewriteSubjectScore),
        greylistScore: Number(greylistScore),
        rejectScore: Number(rejectScore),
        autoDeleteScore: Number(autoDeleteScore),
        allowlist: parseEntries(allowlistText),
        blocklist: parseEntries(blocklistText),
      })
      policyForm.markSaved()
      policyForm.setValues(spamPolicyFormValues(res.settings))
      await loadAll()
      pushToast({
        title: t('xpanelEmail.spamFilters.spamFilterPolicySaved'),
        tone: 'ok',
      })
    } catch (err) {
      pushToast({
        title: t('xpanelEmail.spamFilters.couldNotSaveSpamSettings'),
        description: getErrorDetail(err, t('states.errorDefaultBody')).message,
        tone: 'bad',
      })
    } finally {
      setSaving(false)
    }
  }

  const handleSaveGreylisting = async () => {
    if (saving || !greylistRev) return
    setSaving(true)
    try {
      const res = await apiPut<GreylistingView>('/api/account/mailx/greylisting', {
        domains: greylistDomains.filter(d => d.enabled).map(d => d.domain),
        expectedRevision: greylistRev,
      })
      greylistForm.markSaved()
      greylistForm.setValues(greylistFormValues(res))
      await loadAll()
      pushToast({ title: t('xpanelEmail.spamFilters.greylistingUpdated'), tone: 'ok' })
    } catch (err) {
      pushToast({
        title: t('xpanelEmail.spamFilters.couldNotUpdateGreylisting'),
        description: getErrorDetail(err, t('states.errorDefaultBody')).message,
        tone: 'bad',
      })
    } finally {
      setSaving(false)
    }
  }

  const handleApplyMailTools = async () => {
    if (!toolsView?.compositeRevision) return
    try {
      await apiPost('/api/account/mailx/mail-tools/apply', {
        expectedRevision: toolsView.compositeRevision,
      })
      pushToast({ title: t('xpanelEmail.spamFilters.mailboxPreferencesApplied'), tone: 'ok' })
      await loadAll()
    } catch (err) {
      pushToast({
        title: t('xpanelEmail.spamFilters.applyFailed'),
        description: getErrorDetail(err, t('states.errorDefaultBody')).message,
        tone: 'bad',
      })
    }
  }

  const handleTrainMailbox = async (mailbox: string, direction: 'spam' | 'ham') => {
    if (!toolsView?.compositeRevision) return
    setTrainingMailbox(`${mailbox}:${direction}`)
    try {
      await apiPost('/api/account/mailx/mail-tools/learn', {
        mailbox,
        direction,
        expectedRevision: toolsView.compositeRevision,
      })
      pushToast({
        title: t('xpanelEmail.spamFilters.filterTrainingQueued'),
        description: `${mailbox} (${direction})`,
        tone: 'ok',
      })
    } catch (err) {
      pushToast({
        title: t('xpanelEmail.spamFilters.couldNotStartTraining'),
        description: getErrorDetail(err, t('states.errorDefaultBody')).message,
        tone: 'bad',
      })
    } finally {
      setTrainingMailbox(null)
    }
  }

  const mailboxColumns = useMemo<DataTableColumn<MailboxSpamToolRow>[]>(() => [
    {
      id: 'mailbox',
      header: t('xpanelEmail.common.mailbox'),
      sortValue: row => row.mailbox,
      mobileRole: 'primary',
      cell: row => <span className="font-medium text-text"><LtrCode>{row.mailbox}</LtrCode></span>,
    },
    {
      id: 'native',
      header: t('xpanelEmail.spamFilters.serverState'),
      mobileRole: 'metric',
      cell: row => <ApplicationBadge state={row.native} />,
    },
    {
      id: 'effects',
      header: t('xpanelEmail.spamFilters.activeRules'),
      mobileRole: 'secondary',
      cell: row =>
        row.effects ? (
          <div className="flex flex-wrap gap-1.5">
            {row.effects.allowlist && <StatusBadge tone="ok" label={t('xpanelEmail.spamFilters.allowlist')} />}
            {row.effects.blocklist && <StatusBadge tone="bad" label={t('xpanelEmail.spamFilters.blocklist')} />}
            {row.effects.spamBox && <StatusBadge tone="info" label={t('xpanelEmail.spamFilters.spamBox')} />}
            {row.effects.autoDelete && <StatusBadge tone="warn" label={t('xpanelEmail.spamFilters.autodelete')} />}
          </div>
        ) : (
          <span className="text-[13px] text-muted">{t('xpanelEmail.spamFilters.inheritsAccountPolicy')}</span>
        ),
    },
  ], [t])

  const mailboxActions = useMemo<readonly RowAction<MailboxSpamToolRow>[]>(() => [
    {
      id: 'ham',
      action: row => (
        <Button
          variant="secondary"
          size="sm"
          disabled={!toolsView?.capabilities.learning}
          loading={trainingMailbox === `${row.mailbox}:ham`}
          onClick={() => { void handleTrainMailbox(row.mailbox, 'ham') }}
        >
          {t('xpanelEmail.spamFilters.trainHam')}
        </Button>
      ),
    },
    {
      id: 'spam',
      action: row => (
        <Button
          variant="secondary"
          size="sm"
          disabled={!toolsView?.capabilities.learning}
          loading={trainingMailbox === `${row.mailbox}:spam`}
          onClick={() => { void handleTrainMailbox(row.mailbox, 'spam') }}
        >
          {t('xpanelEmail.spamFilters.trainSpam')}
        </Button>
      ),
    },
  ], [t, toolsView, trainingMailbox])

  const greylistColumns = useMemo<DataTableColumn<GreylistDomainRow>[]>(() => [
    {
      id: 'domain',
      header: t('xpanelEmail.common.domain'),
      sortValue: row => row.domain,
      mobileRole: 'primary',
      cell: row => <span className="font-medium text-text"><LtrCode>{row.domain}</LtrCode></span>,
    },
    {
      id: 'enabled',
      header: t('xpanelEmail.spamFilters.greylisting'),
      align: 'end',
      mobileRole: 'metric',
      cell: row => (
        <div className="inline-flex justify-end">
          <Switch
            label={row.domain}
            labelHidden
            checked={row.enabled}
            onCheckedChange={(next) => {
              setGreylistDomains(prev =>
                prev.map(d => (d.domain === row.domain ? { ...d, enabled: next } : d)),
              )
            }}
          />
        </div>
      ),
    },
  ], [t])

  return (
    <EmailPageShell
      {...props}
      primaryAction={activeTab === 'verification' ? undefined : {
        label:
          activeTab === 'greylist'
            ? t('xpanelEmail.spamFilters.saveGreylisting')
            : t('common.save'),
        icon: <Check className="size-4" />,
        disabled: loading || saving || (activeTab === 'greylist' && !greylistRev),
        onClick: () => {
          if (activeTab === 'greylist') {
            void handleSaveGreylisting()
          } else {
            void handleSavePolicy()
          }
        },
      }}
      secondaryActions={[
        {
          id: 'refresh',
          label: t('common.refresh'),
          icon: <RefreshCw className="size-4" />,
          onSelect: () => {
            void loadAll()
          },
        },
      ]}
    >
      {loading ? (
        <TableSkeleton rows={5} columns={3} />
      ) : error ? (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={loadAll}
        />
      ) : (
        <Tabs
          value={activeTab}
          onValueChange={setActiveTab}
          items={[
            {
              value: 'policy',
              label: t('xpanelEmail.spamFilters.thresholdsLists'),
              content: (
                <div className="space-y-6">
                  <Card>
                    <CardHeader
                      title={t('xpanelEmail.spamFilters.spamassassinRspamdFiltering')}
                      subtitle={
                        updatedAt ? (
                          <span data-ds-ts="true">
                            {t('xpanelEmail.common.lastSaved')} <LtrCode>{formatDateTime(updatedAt, locale)}</LtrCode>
                          </span>
                        ) : undefined
                      }
                      actions={
                        <StatusBadge
                          tone={enabled ? 'ok' : 'neutral'}
                          label={enabled ? t('common.enabled') : t('common.disabled')}
                        />
                      }
                    />
                    <CardBody className="space-y-6">
                      <LiveFormNotice form={policyForm} />
                      <div className="flex flex-wrap gap-x-8 gap-y-2">
                        <Switch
                          className="max-sm:w-full"
                          checked={enabled}
                          onCheckedChange={setEnabled}
                          label={t('xpanelEmail.spamFilters.enableSpamFiltering')}
                          description={t('xpanelEmail.spamFilters.scoreIncomingMessagesBeforeDelivery')}
                        />
                        <Switch
                          className="max-sm:w-full"
                          checked={spamBoxEnabled}
                          onCheckedChange={setSpamBoxEnabled}
                          label={t('xpanelEmail.spamFilters.moveSpamSpamFolder')}
                          description={t('xpanelEmail.spamFilters.routeFlaggedMailAwayInbox')}
                        />
                        <Switch
                          className="max-sm:w-full"
                          checked={autoDeleteSpam}
                          onCheckedChange={setAutoDeleteSpam}
                          label={t('xpanelEmail.spamFilters.autodeleteHighScores')}
                          description={t('xpanelEmail.spamFilters.dropMessagesExceedingAutodeleteScore')}
                        />
                      </div>

                      <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-5 gap-4 pt-4 border-t border-line">
                        <Field label={t('xpanelEmail.spamFilters.addHeaderScore')}>
                          {({ id }) => (
                            <Input
                              id={id}
                              type="number"
                              min={0}
                              max={100}
                              step={0.5}
                              technicalLtr
                              value={addHeaderScore}
                              onChange={e => setAddHeaderScore(e.target.value)}
                            />
                          )}
                        </Field>
                        <Field label={t('xpanelEmail.spamFilters.rewriteSubjectScore')}>
                          {({ id }) => (
                            <Input
                              id={id}
                              type="number"
                              min={0}
                              max={100}
                              step={0.5}
                              technicalLtr
                              value={rewriteSubjectScore}
                              onChange={e => setRewriteSubjectScore(e.target.value)}
                            />
                          )}
                        </Field>
                        <Field label={t('xpanelEmail.spamFilters.greylistScore')}>
                          {({ id }) => (
                            <Input
                              id={id}
                              type="number"
                              min={0}
                              max={100}
                              step={0.5}
                              technicalLtr
                              value={greylistScore}
                              onChange={e => setGreylistScore(e.target.value)}
                            />
                          )}
                        </Field>
                        <Field label={t('xpanelEmail.spamFilters.rejectScore')}>
                          {({ id }) => (
                            <Input
                              id={id}
                              type="number"
                              min={0}
                              max={100}
                              step={0.5}
                              technicalLtr
                              value={rejectScore}
                              onChange={e => setRejectScore(e.target.value)}
                            />
                          )}
                        </Field>
                        <Field label={t('xpanelEmail.spamFilters.autodeleteScore')}>
                          {({ id }) => (
                            <Input
                              id={id}
                              type="number"
                              min={0}
                              max={100}
                              step={0.5}
                              technicalLtr
                              disabled={!autoDeleteSpam}
                              value={autoDeleteScore}
                              onChange={e => setAutoDeleteScore(e.target.value)}
                            />
                          )}
                        </Field>
                      </div>
                      <p className="text-[13px] text-muted">{t('xpanelEmail.spamFilters.scoreNever')}</p>

                      <div className="grid grid-cols-1 md:grid-cols-2 gap-4 pt-4 border-t border-line">
                        <Field
                          label={t('xpanelEmail.spamFilters.allowlistWhitelist')}
                          hint={t('xpanelEmail.spamFilters.addressesDomainsCidrsOnePer')}
                        >
                          {({ id }) => (
                            <textarea
                              id={id}
                              rows={5}
                              dir="ltr"
                              className="ds-input font-mono"
                              value={allowlistText}
                              onChange={e => setAllowlistText(e.target.value)}
                              placeholder="trusted@partner.com"
                            />
                          )}
                        </Field>
                        <Field
                          label={t('xpanelEmail.spamFilters.blocklistBlacklist')}
                          hint={t('xpanelEmail.spamFilters.addressesDomainsCidrsOnePer')}
                        >
                          {({ id }) => (
                            <textarea
                              id={id}
                              rows={5}
                              dir="ltr"
                              className="ds-input font-mono"
                              value={blocklistText}
                              onChange={e => setBlocklistText(e.target.value)}
                              placeholder="spammer.example"
                            />
                          )}
                        </Field>
                      </div>
                    </CardBody>
                  </Card>
                </div>
              ),
            },
            {
              value: 'mailboxes',
              label: t('xpanelEmail.spamFilters.permailboxTraining'),
              content: partFailure(data?.toolsFailure) ?? (
                <DataTable
                  rows={toolsView?.mailboxes ?? []}
                  columns={mailboxColumns}
                  rowActions={mailboxActions}
                  getRowId={r => r.mailbox}
                  getRowLabel={r => r.mailbox}
                  searchable
                  searchPlaceholder={t('xpanelEmail.spamFilters.searchMailboxes')}
                  searchMatcher={(r, q) => r.mailbox.toLowerCase().includes(q)}
                  emptyTitle={t('xpanelEmail.spamFilters.noMailboxSpamDataAvailable')}
                  emptyDescription={t('xpanelEmail.spamFilters.connectHostAgentInspectLive')}
                  toolbarExtra={
                    <div className="flex flex-wrap items-center gap-2">
                      {toolsView?.engine?.engine && (
                        <StatusBadge tone="info" label={toolsView.engine.engine} />
                      )}
                      <Button
                        variant="secondary"
                        size="sm"
                        leadingIcon={<ShieldAlert className="size-3.5" />}
                        disabled={!toolsView?.compositeRevision}
                        onClick={() => { void handleApplyMailTools() }}
                      >
                        {t('xpanelEmail.spamFilters.applySavedPreferences')}
                      </Button>
                    </div>
                  }
                />
              ),
            },
            {
              value: 'greylist',
              label: t('xpanelEmail.spamFilters.greylisting'),
              content: partFailure(data?.greylistFailure) ?? (
                <div className="space-y-6">
                  <LiveFormNotice form={greylistForm} />
                  <DataTable
                    rows={greylistDomains}
                    columns={greylistColumns}
                    getRowId={r => r.domain}
                    getRowLabel={r => r.domain}
                    searchable
                    searchPlaceholder={t('xpanelEmail.common.searchDomains')}
                    searchMatcher={(r, q) => r.domain.toLowerCase().includes(q)}
                    emptyTitle={t('xpanelEmail.common.noHostedDomains')}
                    toolbarExtra={<ApplicationBadge state={greylistState} />}
                  />
                </div>
              ),
            },
            {
              value: 'verification',
              label: t('xpanelEmail.spamFilters.senderVerification'),
              content: <MailboxVerification />,
            },
          ]}
        />
      )}
    </EmailPageShell>
  )
}
