import { KeyRound, Pencil, Plus, Send, Trash2 } from 'lucide-react'
import { useState } from 'react'
import { Bdi } from '../../components/Bdi.tsx'
import { Button } from '../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../components/Card.tsx'
import { CodeBlock } from '../../components/CodeBlock.tsx'
import { ConfirmDialog } from '../../components/ConfirmDialog.tsx'
import { Dialog } from '../../components/Dialog.tsx'
import { EmptyState } from '../../components/EmptyState.tsx'
import { StatusBadge } from '../../components/StatusBadge.tsx'
import { useToast } from '../../components/Toast.tsx'
import { ApiError, apiDelete, apiPost } from '../../lib/api-client.ts'
import { formatNumber } from '../../lib/formatters.ts'
import { useI18n } from '../../lib/i18n.tsx'
import { ChannelForm } from './ChannelForm.tsx'
import { channelTypeLabel, secretLabel, sendError } from './channel-words.ts'
import { resultTone } from './labels.ts'
import type { AlertChannel, AlertingScope, ChannelsView, TestResult } from './types.ts'

/** Where a channel sends, as the list shows it; a Slack or Discord address is its secret and stays hidden. */
function target(c: AlertChannel): string | null {
  switch (c.type) {
    case 'email': return c.settings.addresses.join(', ')
    case 'telegram': return c.settings.chatId
    case 'sms': return c.settings.to.join(', ')
    case 'webhook': return c.settings.url
    case 'ntfy': return `${c.settings.server}/${c.settings.topic}`
    case 'browser': return c.settings.browsers.map(b => b.label).join(', ') || null
    case 'slack':
    case 'discord': return null
  }
}

export function ChannelsTab({ base, scope, view, onChanged }: {
  readonly base: string
  readonly scope: AlertingScope
  readonly view: ChannelsView
  readonly onChanged: () => void
}) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const [editing, setEditing] = useState<AlertChannel | 'new' | null>(null)
  const [deleting, setDeleting] = useState<AlertChannel | null>(null)
  const [busy, setBusy] = useState<string | null>(null)
  const [results, setResults] = useState<Readonly<Record<string, readonly TestResult[]>>>({})
  const [shownKey, setShownKey] = useState<{ readonly name: string; readonly key: string } | null>(null)
  const full = view.channels.length >= view.limit

  const fail = (title: string, err: unknown) => pushToast({
    tone: err instanceof ApiError && err.unknownOutcome ? 'warn' : 'bad',
    title,
    description: err instanceof ApiError ? err.message : t('states.errorDefaultBody'),
  })

  const test = async (c: AlertChannel) => {
    setBusy(`${c.id}:test`)
    try {
      const res = await apiPost<{ results: readonly TestResult[] }>(`${base}/channels/${encodeURIComponent(c.id)}/test`)
      setResults(r => ({ ...r, [c.id]: res.results }))
      const sent = res.results.filter(r => r.result === 'sent').length
      pushToast({
        tone: sent === res.results.length && sent > 0 ? 'ok' : 'warn',
        title: t('alertChannels.channels.testDone', { sent, total: res.results.length }),
      })
      onChanged()
    } catch (err) {
      fail(t('alertChannels.channels.testFailed'), err)
    } finally {
      setBusy(null)
    }
  }

  const rotate = async (c: AlertChannel) => {
    setBusy(`${c.id}:key`)
    try {
      const res = await apiPost<{ signingKey: string }>(`${base}/channels/${encodeURIComponent(c.id)}/signing-key`)
      setShownKey({ name: c.name, key: res.signingKey })
      onChanged()
    } catch (err) {
      fail(t('alertChannels.channels.rotateFailed'), err)
    } finally {
      setBusy(null)
    }
  }

  const remove = async (c: AlertChannel) => {
    try {
      await apiDelete(`${base}/channels/${encodeURIComponent(c.id)}`)
      pushToast({ tone: 'ok', title: t('alertChannels.channels.deleted', { name: c.name }) })
      onChanged()
    } catch (err) {
      fail(t('alertChannels.channels.deleteFailed'), err)
      throw err
    }
  }

  const state = (c: AlertChannel) => !c.enabled
    ? <StatusBadge tone="neutral" label={t('alertChannels.channels.off')} />
    : c.configured
      ? <StatusBadge tone="ok" label={t('alertChannels.channels.ready')} />
      : <StatusBadge tone="warn" label={t('alertChannels.channels.notConfigured')} />

  return (
    <div className="flex flex-col gap-6">
      <div className="flex flex-wrap items-center gap-4">
        <p className="text-sm text-muted">
          {t('alertChannels.channels.limit', { count: formatNumber(view.channels.length, locale), limit: formatNumber(view.limit, locale) })}
        </p>
        <Button className="ms-auto" variant="primary" leadingIcon={<Plus className="size-4" aria-hidden="true" />}
          disabled={full} onClick={() => setEditing('new')}>
          {t('alertChannels.channels.add')}
        </Button>
      </div>
      {view.channels.length === 0 ? (
        <EmptyState title={t('alertChannels.channels.emptyTitle')} description={t(`alertChannels.channels.emptyBody.${scope}`)}
          action={<Button variant="secondary" onClick={() => setEditing('new')}>{t('alertChannels.channels.add')}</Button>} />
      ) : (
        <ul className="grid grid-cols-1 gap-4 lg:grid-cols-2" aria-label={t('alerting.tabs.channels')}>
          {view.channels.map(c => (
            <li key={c.id} className="lg:last:odd:col-span-2">
              <Card className="@container h-full">
                <CardHeader
                  title={<span className="flex flex-wrap items-center gap-2">{c.name} {state(c)}</span>}
                  subtitle={channelTypeLabel(t, c.type)}
                />
                <CardBody className="flex flex-col gap-4">
                  <dl className="grid grid-cols-1 gap-4 @min-[22rem]:grid-cols-2 @min-[56rem]:grid-cols-4">
                    {target(c) !== null ? (
                      <div className="flex min-w-0 flex-col gap-2">
                        <dt className="text-sm text-muted">{t('alertChannels.channels.sendsTo')}</dt>
                        <dd className="wrap-anywhere"><Bdi>{target(c)}</Bdi></dd>
                      </div>
                    ) : null}
                    <div className="flex flex-col gap-2">
                      <dt className="text-sm text-muted">{t('alertChannels.channels.receives')}</dt>
                      <dd>
                        {t('alertChannels.channels.fromSeverity', { severity: t(`alerting.severity.${c.minSeverity}`) })}
                        {' · '}
                        {c.categories.map(cat => t(`alerting.category.${cat}`)).join(', ')}
                      </dd>
                    </div>
                    <div className="flex flex-col gap-2">
                      <dt className="text-sm text-muted">{t('alertChannels.channels.mode')}</dt>
                      <dd>
                        {t(c.escalation ? 'alertChannels.channels.escalationOnly' : 'alertChannels.channels.everyNotice')}
                        {scope !== 'account' && c.accounts ? ` · ${t('alertChannels.channels.withAccounts')}` : ''}
                      </dd>
                    </div>
                    {c.secret ? (
                      <div className="flex flex-col gap-2">
                        <dt className="text-sm text-muted">{secretLabel(t, c.secret.field)}</dt>
                        <dd>
                          {c.secret.fingerprint
                            ? <>{t('alertChannels.channels.fingerprint')} <Bdi><code>{c.secret.fingerprint}</code></Bdi></>
                            : t(c.secret.set ? 'alertChannels.channels.secretSet' : 'alertChannels.channels.secretMissing')}
                        </dd>
                      </div>
                    ) : null}
                  </dl>
                  {results[c.id] ? (
                    <ul className="flex flex-col gap-2" aria-label={t('alertChannels.channels.testResults')}>
                      {results[c.id]!.map((r, i) => (
                        <li key={`${r.to ?? ''}:${i}`} className="flex flex-wrap items-center gap-2 text-sm">
                          <StatusBadge tone={resultTone[r.result]} label={t(`alerting.result.${r.result}`)} />
                          {r.to ? <Bdi>{r.to}</Bdi> : null}
                          {r.error ? <span className="text-muted">{sendError(t, r.error, r.status)}</span> : null}
                          {r.providerMessage ? <span className="text-muted">{t('alerting.deliveries.providerSaid')} <Bdi>{r.providerMessage}</Bdi></span> : null}
                        </li>
                      ))}
                    </ul>
                  ) : null}
                  <div className="flex flex-wrap gap-2">
                    <Button size="sm" variant="secondary" leadingIcon={<Send className="size-4" aria-hidden="true" />}
                      loading={busy === `${c.id}:test`} disabled={busy !== null || !c.enabled}
                      onClick={() => void test(c)}>
                      {t('alertChannels.channels.test')}
                    </Button>
                    <Button size="sm" variant="ghost" leadingIcon={<Pencil className="size-4" aria-hidden="true" />}
                      onClick={() => setEditing(c)}>
                      {t('alertChannels.channels.edit')}
                    </Button>
                    {c.type === 'webhook' ? (
                      <Button size="sm" variant="ghost" leadingIcon={<KeyRound className="size-4" aria-hidden="true" />}
                        loading={busy === `${c.id}:key`} disabled={busy !== null}
                        onClick={() => void rotate(c)}>
                        {t('alertChannels.channels.rotate')}
                      </Button>
                    ) : null}
                    <Button size="sm" variant="ghost" leadingIcon={<Trash2 className="size-4" aria-hidden="true" />}
                      onClick={() => setDeleting(c)}>
                      {t('alertChannels.channels.delete')}
                    </Button>
                  </div>
                </CardBody>
              </Card>
            </li>
          ))}
        </ul>
      )}
      <ChannelForm
        base={base}
        scope={scope}
        channel={editing === 'new' ? null : editing}
        open={editing !== null}
        onOpenChange={open => { if (!open) setEditing(null) }}
        onChanged={onChanged}
        onSaved={(name, key) => {
          setEditing(null)
          if (key) setShownKey({ name, key })
          onChanged()
        }}
      />
      <ConfirmDialog
        reversible={false}
        open={deleting !== null}
        onOpenChange={open => { if (!open) setDeleting(null) }}
        title={t('alertChannels.channels.deleteTitle')}
        description={t('alertChannels.channels.deleteBody')}
        targetLabel={deleting?.name ?? ''}
        confirmLabel={t('alertChannels.channels.delete')}
        destructive
        onConfirm={async () => { if (deleting) await remove(deleting); setDeleting(null) }}
      />
      <Dialog
        open={shownKey !== null}
        onOpenChange={open => { if (!open) setShownKey(null) }}
        title={t('alertChannels.channels.keyTitle', { name: shownKey?.name ?? '' })}
        description={t('alertChannels.channels.keyBody')}
        footer={
          <Button variant="primary" onClick={() => setShownKey(null)}>{t('alertChannels.channels.keyDone')}</Button>
        }
      >
        <CodeBlock title={t('alertChannels.channels.key')} wrap code={shownKey?.key ?? ''} />
      </Dialog>
    </div>
  )
}
