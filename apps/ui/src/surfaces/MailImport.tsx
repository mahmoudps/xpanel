import { useEffect, useRef, useState } from 'react'
import { Bdi } from '../components/Bdi.tsx'
import { Button, Drawer, ErrorState, Field, Form, Input, Select, Skeleton, useToast } from '../components/index.ts'
import { ProgressMeter } from '../components/ProgressMeter.tsx'
import { apiDelete, apiGet, apiPost } from '../lib/api-client.ts'
import { formatNumber } from '../lib/formatters.ts'
import { useI18n } from '../lib/i18n.tsx'
import type { JobStatus, Meter } from '../lib/jobs.ts'
import { useLiveResource } from '../lib/live-resource.ts'
import { mailFolderLabel } from '../lib/mail-folders.ts'
import { messageOf } from './mailbox-tools.ts'

interface ImportRun {
  readonly id: string
  readonly status: JobStatus
  readonly startedAt: string
  readonly finishedAt: string | null
  readonly meter: Meter | null
  readonly messages: number | null
  readonly error: string | null
  readonly reason: string | null
}

interface FoundFolder {
  readonly folder: string
  readonly messages: number
}

const running = (job: ImportRun | null | undefined) => job?.status === 'running' || job?.status === 'queued'

/** Brings the mail of a mailbox elsewhere into this one: signs in and shows what is there first, then copies. */
export function MailImport({ userId, mailbox, onClose }: {
  /** For the owner of the account; without it the mailbox signed in does it for itself. */
  readonly userId?: string
  readonly mailbox: string
  readonly onClose: () => void
}) {
  const path = userId ? `/api/service-users/${encodeURIComponent(userId)}/import-mail` : '/api/webmail/import-mail'
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const [source, setSource] = useState({ host: '', port: '993', user: '', password: '' })
  const [found, setFound] = useState<readonly FoundFolder[] | null>(null)
  const [left, setLeft] = useState<ReadonlySet<string>>(new Set())
  const [busy, setBusy] = useState(false)
  const [again, setAgain] = useState(false)
  const [problem, setProblem] = useState<string | null>(null)
  const { data, loading, error, reload } = useLiveResource(signal => apiGet<{ job: ImportRun | null }>(path, { signal }), { deps: [path] })
  const job = data?.job ?? null
  const active = running(job)
  const latest = useRef(reload)
  latest.current = reload
  useEffect(() => {
    if (!active) return
    const timer = window.setInterval(() => void latest.current(), 2000)
    return () => window.clearInterval(timer)
  }, [active])

  const change = (part: Partial<typeof source>) => {
    setSource(current => ({ ...current, ...part }))
    setFound(null)
  }
  const attempt = async (work: () => Promise<void>) => {
    setBusy(true)
    setProblem(null)
    try {
      await work()
    } catch (err) {
      setProblem(messageOf(err, t('states.errorDefaultBody')))
    } finally {
      setBusy(false)
    }
  }
  const body = { host: source.host.trim(), port: Number(source.port), user: source.user.trim(), password: source.password }
  const check = () => attempt(async () => {
    const said = await apiPost<{ folders: readonly FoundFolder[] }>(`${path}/check`, body)
    setLeft(new Set())
    setFound(said.folders)
  })
  const start = () => attempt(async () => {
    await apiPost(path, { ...body, exclude: [...left] })
    change({ password: '' })
    setAgain(false)
    await reload()
  })
  const stop = () => attempt(async () => {
    await apiDelete(path)
    pushToast({ tone: 'info', title: t('mailboxTools.mailImport.stopping') })
    await reload()
  })

  const showsForm = !loading && !error && !active && (!job || again)
  const chosen = found?.filter(row => !left.has(row.folder)) ?? []
  const total = chosen.reduce((sum, row) => sum + row.messages, 0)
  return (
    <Drawer
      open
      onOpenChange={next => { if (!next) onClose() }}
      title={t('mailboxTools.mailImport.title')}
      description={<Bdi className="font-mono wrap-anywhere">{mailbox}</Bdi>}
      footer={(
        <>
          <Button onClick={onClose}>{t('common.close')}</Button>
          {showsForm && (found ? (
            <Button variant="primary" loading={busy} disabled={!chosen.length} onClick={() => void start()}>{t('mailboxTools.mailImport.start')}</Button>
          ) : (
            <Button variant="primary" type="submit" form="mail-import" loading={busy}>{t('mailboxTools.mailImport.check')}</Button>
          ))}
          {!showsForm && job && !active && (
            <Button variant="primary" onClick={() => setAgain(true)}>{t('mailboxTools.mailImport.again')}</Button>
          )}
        </>
      )}
    >
      <div className="space-y-6">
        {problem && <p role="alert" className="text-bad wrap-anywhere">{problem}</p>}
        {loading ? <Skeleton className="h-24" /> : error ? (
          <ErrorState message={messageOf(error, t('states.errorDefaultBody'))} onRetry={reload} />
        ) : !showsForm && job ? (
          <>
            <ProgressMeter
              title={t('mailboxTools.mailImport.title')}
              status={job.status}
              meter={job.meter}
              error={job.error}
              onCancel={active ? () => void stop() : undefined}
              cancelRequested={busy}
            />
            {!active && job.messages !== null && (
              <p role="status">{t('mailboxTools.mailImport.brought', { count: job.messages })}</p>
            )}
            <p className="text-[13px] leading-(--ds-lh-13) text-text-2">
              {t(active ? 'mailboxTools.mailImport.mayClose' : 'mailboxTools.mailImport.againNote')}
            </p>
          </>
        ) : (
          <Form id="mail-import" className="ds-form" onSubmit={() => void check()}>
            <p className="text-[14px] leading-(--ds-lh-14) text-text-2">{t('mailboxTools.mailImport.note')}</p>
            <div className="grid gap-4 sm:grid-cols-[minmax(0,1fr)_minmax(0,12rem)]">
              <Field label={t('mailboxTools.mailImport.server')} required name="host">
                {({ id }) => (
                  <Input id={id} technicalLtr placeholder="imap.example.com" value={source.host} autoComplete="off"
                    onChange={event => change({ host: event.target.value })} disabled={busy} />
                )}
              </Field>
              <Field label={t('mailboxTools.mailImport.port')} name="port">
                {({ id }) => (
                  <Select id={id} value={source.port} onValueChange={port => change({ port })}
                    options={[{ value: '993', label: '993 (TLS)' }, { value: '143', label: '143 (STARTTLS)' }]} />
                )}
              </Field>
            </div>
            <Field label={t('mailboxTools.mailImport.user')} required name="user">
              {({ id }) => (
                <Input id={id} technicalLtr placeholder="name@example.com" value={source.user} autoComplete="off"
                  onChange={event => change({ user: event.target.value })} disabled={busy} />
              )}
            </Field>
            <Field label={t('mailboxTools.mailImport.password')} required name="password" hint={t('mailboxTools.mailImport.passwordNote')}>
              {({ id, describedBy }) => (
                <Input id={id} aria-describedby={describedBy} type="password" allowPasswordToggle autoComplete="off" value={source.password}
                  onChange={event => change({ password: event.target.value })} disabled={busy} />
              )}
            </Field>
            {found && (
              <fieldset className="space-y-3">
                <legend className="font-semibold">{t('mailboxTools.mailImport.folders')}</legend>
                <ul className="max-h-80 divide-y divide-line overflow-y-auto">
                  {found.map(row => (
                    <li key={row.folder}>
                      <label className="flex min-h-11 items-center gap-3 py-1">
                        <input type="checkbox" className="size-4 shrink-0 accent-accent" checked={!left.has(row.folder)} disabled={busy}
                          onChange={event => {
                            const next = new Set(left)
                            if (event.target.checked) next.delete(row.folder)
                            else next.add(row.folder)
                            setLeft(next)
                          }} />
                        <span className="min-w-0 grow wrap-anywhere" dir="auto">{mailFolderLabel(row.folder, locale)}</span>
                        <span className="tabular-nums text-text-2">{formatNumber(row.messages, locale)}</span>
                      </label>
                    </li>
                  ))}
                </ul>
                <p role="status" className="text-[13px] leading-(--ds-lh-13) text-text-2">{t('mailboxTools.mailImport.total', { count: total })}</p>
              </fieldset>
            )}
          </Form>
        )}
      </div>
    </Drawer>
  )
}
