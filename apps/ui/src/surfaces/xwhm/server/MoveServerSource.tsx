import { RefreshCw } from 'lucide-react'
import { Fragment, useEffect, useId, useRef, useState, type ReactNode } from 'react'
import { Link } from 'react-router'
import {
  Bdi, Button, Card, CardBody, CardHeader, CodeBlock, Columns, ErrorState, Field, Form, Input, IsolatedText, Skeleton, useForm,
} from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatBytes, formatDateTime } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { sourceName, type Endpoint, type SourceFacts, type SourcePanel, type knownSources } from './move-server.ts'
import { extractErrorInfo } from './shared.tsx'
import './messages.ts'

const PANELS: Readonly<Record<Exclude<SourcePanel, 'linux'>, string>> = {
  cpanel: 'cPanel', xpanel: 'xPanel', directadmin: 'DirectAdmin', plesk: 'Plesk', hestia: 'HestiaCP', cyberpanel: 'CyberPanel', aapanel: 'aaPanel', virtualmin: 'Virtualmin', cloudpanel: 'CloudPanel',
}

/** The command that prints on the source the fingerprint of the key it offered. */
const keyCommand = (type: string) =>
  `ssh-keygen -lf /etc/ssh/ssh_host_${/ed25519|ecdsa/.exec(type)?.[0] ?? 'rsa'}_key.pub`

/** The heading of a card that takes the place of the one the reader acted in. */
function useFocusedTitle(focused: boolean) {
  const title = useRef<HTMLSpanElement>(null)
  useEffect(() => { if (focused) title.current?.focus() }, [focused])
  return title
}

interface ConnectProps {
  readonly known: ReturnType<typeof knownSources>
  readonly enabled: boolean
  /** The source whose accounts are read now. */
  readonly reading: Endpoint | null
  readonly error: string | null
  /** The reader left another source, so this card takes the place of the button that is gone. */
  readonly focused: boolean
  readonly onRead: (source: Endpoint) => void
}

/** The way to a source: one that was used before, or a new one whose host key is confirmed first. */
export function ConnectSource({ known, enabled, reading, error, focused, onRead }: ConnectProps) {
  const { t, locale } = useI18n()
  const title = useFocusedTitle(focused)
  const form = useForm()
  const [host, setHost] = useState('')
  const [port, setPort] = useState('22')
  const [scanning, setScanning] = useState(false)
  const [hostKeys, setHostKeys] = useState<readonly { readonly type: string; readonly fingerprint: string }[] | null>(null)
  const [scanError, setScanError] = useState<string | null>(null)
  const beforeId = useId()
  const newId = useId()
  const busy = scanning || reading !== null
  const typed = { host: host.trim(), port: Number(port) }
  const validPort = Number.isInteger(typed.port) && typed.port > 0 && typed.port <= 65535
  const confirmed = known.find(source => source.host === typed.host.toLowerCase() && source.port === typed.port)

  const change = (set: (value: string) => void, value: string) => {
    set(value)
    setHostKeys(null)
    setScanError(null)
  }
  // Trust on first use: the source shows its host key, and root confirms it before anything is read.
  const scan = async () => {
    if (busy || !validPort) return
    setScanning(true)
    setHostKeys(null)
    setScanError(null)
    try {
      const found = await apiPost<{ hostKeys: readonly { type: string; fingerprint: string }[] }>('/api/transfers/cpanel-imports/ssh', typed)
      setHostKeys(found.hostKeys)
    } catch (err) {
      if (!form.refuse(err)) setScanError(extractErrorInfo(err, locale).message)
    } finally {
      setScanning(false)
    }
  }

  return (
    <Card aria-busy={busy}>
      <CardHeader title={<span ref={title} tabIndex={-1}>{t('xwhmServer.moveServer.source')}</span>} subtitle={t('xwhmServer.moveServer.sourceIntro')} />
      <CardBody className="grid gap-6">
        {known.length > 0 && (
          <section aria-labelledby={beforeId} className="grid gap-2">
            <h3 id={beforeId} className="text-[14px] leading-(--ds-lh-14) font-semibold text-text">{t('xwhmServer.moveServer.usedBefore')}</h3>
            <ul className="grid list-none gap-2 p-0">
              {known.map(source => (
                <li key={sourceName(source)} className="flex min-w-0 flex-wrap items-center gap-x-4 gap-y-2 rounded-control border border-line p-3">
                  <div className="grid min-w-0 grow basis-40 gap-1">
                    <Bdi className="font-medium wrap-anywhere">{sourceName(source)}</Bdi>
                    <span className="text-[13px] leading-(--ds-lh-13) text-muted">
                      {t('xwhmServer.moveServer.lastUsed')} <Bdi>{formatDateTime(source.usedAt, locale)}</Bdi>
                    </span>
                  </div>
                  <Button
                    variant="primary"
                    disabled={busy || !enabled}
                    loading={reading !== null && sourceName(reading) === sourceName(source)}
                    onClick={() => onRead(source)}
                  >
                    {t('xwhmServer.moveServer.readAccounts')}
                  </Button>
                </li>
              ))}
            </ul>
          </section>
        )}
        <section aria-labelledby={known.length ? newId : undefined} className="grid gap-4">
          {known.length > 0 && <h3 id={newId} className="text-[14px] leading-(--ds-lh-14) font-semibold text-text">{t('xwhmServer.moveServer.anotherServer')}</h3>}
          <Form form={form} onSubmit={() => void scan()} className="grid gap-4">
            <div className="grid gap-4 @min-[32rem]/page:grid-cols-[minmax(0,1fr)_8rem]">
              <Field required name="host" label={t('xwhmServer.moveServer.host')}>
                {({ id, describedBy, invalid }) => (
                  <Input id={id} technicalLtr aria-describedby={describedBy} aria-invalid={invalid || undefined} disabled={busy} value={host} onChange={event => change(setHost, event.target.value)} />
                )}
              </Field>
              <Field required name="port" label={t('xwhmServer.moveServer.sshPort')} error={validPort ? null : t('xwhmServer.common.enterPort165535')}>
                {({ id, describedBy, invalid }) => (
                  <Input id={id} type="number" technicalLtr min={1} max={65535} aria-describedby={describedBy} aria-invalid={invalid || undefined} disabled={busy} value={port} onChange={event => change(setPort, event.target.value)} />
                )}
              </Field>
            </div>
            <div>
              <Button type="submit" variant={hostKeys?.length || known.length ? 'secondary' : 'primary'} loading={scanning} disabled={busy || !enabled || !validPort}>
                {t('xwhmServer.moveServer.connect')}
              </Button>
            </div>
          </Form>
          <div aria-live="polite" className="grid gap-4 empty:hidden">
            {hostKeys?.length === 0 && <p className="text-warn">{t('xwhmServer.moveServer.noHostKey')}</p>}
            {hostKeys?.map(key => (
              <div key={key.fingerprint} className="grid min-w-0 gap-4 rounded-control border border-line bg-subtle p-4">
                <p className="text-[14px] leading-(--ds-lh-14) wrap-anywhere">
                  <IsolatedText text={t('xwhmServer.moveServer.compareKey', { host: typed.host })} tokens={[typed.host]} />
                </p>
                <Bdi className="font-mono font-medium wrap-anywhere">{key.fingerprint}</Bdi>
                <CodeBlock language="bash" title={t('xwhmServer.moveServer.compareCommand')} code={keyCommand(key.type)} />
                {confirmed && confirmed.hostKeyFingerprint !== key.fingerprint && <p className="text-bad">{t('xwhmServer.moveServer.keyChanged')}</p>}
                <div>
                  <Button variant="primary" loading={reading !== null && sourceName(reading) === sourceName(typed)} disabled={busy || !enabled} onClick={() => onRead({ ...typed, hostKeyFingerprint: key.fingerprint })}>
                    {t('xwhmServer.moveServer.trustAndRead')}
                  </Button>
                </div>
              </div>
            ))}
            {reading && <p className="text-text-2"><IsolatedText text={t('xwhmServer.moveServer.reading', { host: reading.host })} tokens={[reading.host]} /></p>}
          </div>
          {!busy && (scanError ?? error) && <p role="alert" className="text-bad wrap-anywhere">{scanError ?? error}</p>}
        </section>
      </CardBody>
    </Card>
  )
}

/** The key this server signs in with, for root to add on the source. */
export function TransferKey() {
  const { t, locale } = useI18n()
  const key = useLiveResource(signal => apiGet<{ publicKey: string; fingerprint: string; addCommand: string }>('/api/transfers/ssh-key', { signal }), { topics: [] })
  return (
    <Card>
      <CardHeader title={t('xwhmServer.moveServer.transferKey')} />
      <CardBody className="grid gap-4">
        <p className="text-[14px] leading-(--ds-lh-14) text-text-2">{t('xwhmServer.moveServer.transferKeyHelp')}</p>
        {key.data ? (
          <>
            <CodeBlock language="bash" title={t('xwhmServer.moveServer.addKeyCommand')} code={key.data.addCommand} />
            <CodeBlock language="authorized_keys" title={t('xwhmServer.moveServer.publicKey')} code={key.data.publicKey} />
            <p className="text-[13px] leading-(--ds-lh-13) text-muted wrap-anywhere">{t('xwhmServer.moveServer.fingerprint')} <Bdi className="font-mono">{key.data.fingerprint}</Bdi></p>
          </>
        ) : key.error
          ? <ErrorState message={extractErrorInfo(key.error, locale).message} onRetry={() => void key.reload()} />
          : <Skeleton heightClass="h-32" />}
      </CardBody>
    </Card>
  )
}

interface FactsProps {
  readonly endpoint: Endpoint
  /** Null until the source answered. */
  readonly source: SourceFacts | null
  readonly reading: boolean
  readonly error: string | null
  /** The reader chose this source just now, so its card takes the place of the button that is gone. */
  readonly focused: boolean
  readonly onRead: () => void
  readonly onChange: () => void
}

/** The source that is moved, as it was read. */
export function SourceFactsCard({ endpoint, source, reading, error, focused, onRead, onChange }: FactsProps) {
  const { t, locale } = useI18n()
  const title = useFocusedTitle(focused)
  const size = (bytes: number | null) => bytes === null || !Number.isFinite(bytes) ? t('xwhmServer.moveServer.unknown') : <Bdi className="whitespace-nowrap">{formatBytes(bytes, locale)}</Bdi>
  const names = source?.unlisted?.join(', ') ?? ''
  const facts: readonly (readonly [string, ReactNode])[] = source ? [
    [t('xwhmServer.moveServer.panel'), source.panel === 'linux' ? t('xwhmServer.moveServer.noPanel') : <Bdi>{PANELS[source.panel]}</Bdi>],
    [t('xwhmServer.moveServer.os'), source.os ? <Bdi>{source.os}</Bdi> : t('xwhmServer.moveServer.unknown')],
    [t('xwhmServer.moveServer.freeThere'), size(source.freeBytes)],
    [t('xwhmServer.moveServer.freeHere'), size(source.stagingFreeBytes)],
    ...(source.homeFreeBytes === undefined ? [] : [[t('xwhmServer.moveServer.freeHomes'), size(source.homeFreeBytes)] as const]),
    [t('xwhmServer.moveServer.freeMemory'), size(source.memoryFreeBytes)],
    [t('xwhmServer.moveServer.importLimit'), size(source.importLimit)],
    [t('xwhmServer.moveServer.tools'), <Bdi className="font-mono text-[13px]">{source.tools.length ? source.tools.map((tool, at) => <Fragment key={tool}>{at > 0 && ', '}<span className="whitespace-nowrap">{tool}</span></Fragment>) : '—'}</Bdi>],
  ] : []
  return (
    <Card aria-busy={reading}>
      <CardHeader
        title={<span ref={title} tabIndex={-1}><Bdi>{sourceName(endpoint)}</Bdi></span>}
        subtitle={t('xwhmServer.moveServer.source')}
        actions={<>
          <Button leadingIcon={<RefreshCw className="size-4" />} loading={reading} disabled={reading} onClick={onRead}>{t('xwhmServer.moveServer.readAgain')}</Button>
          <Button disabled={reading} onClick={onChange}>{t('xwhmServer.moveServer.changeServer')}</Button>
        </>}
      />
      <CardBody className="grid gap-4">
        {source ? (
          <dl className="grid grid-cols-2 gap-4 @min-[44rem]/page:flex @min-[44rem]/page:gap-x-8">
            {facts.map(([label, value]) => (
              <div key={label} className="grid min-w-0 content-start gap-2 last:flex-1 last:basis-40">
                <dt className="text-[13px] leading-(--ds-lh-13) text-muted">{label}</dt>
                <dd className="font-medium wrap-anywhere">{value}</dd>
              </div>
            ))}
          </dl>
        ) : reading && <p role="status" className="text-text-2"><IsolatedText text={t('xwhmServer.moveServer.reading', { host: endpoint.host })} tokens={[endpoint.host]} /></p>}
        {source?.otherPanel && <p className="text-warn">{t('xwhmServer.moveServer.otherPanel', { panel: source.otherPanel })}</p>}
        {names && (
          <p className="wrap-anywhere text-warn">
            <IsolatedText text={t('xwhmServer.moveServer.unlisted', { names })} tokens={[names]} />
            {Boolean(source?.unlistedMore) && <> {t('xwhmServer.moveServer.unlistedMore', { count: source!.unlistedMore! })}</>}
          </p>
        )}
        {source?.panel === 'xpanel' && (
          <p role="status">
            {t('xwhmServer.moveServer.linked')}{' '}
            <Link to="/whm/transfers/server" className="text-accent underline underline-offset-2">{t('xwhmServer.moveServer.openMigration')}</Link>
          </p>
        )}
        {!reading && error && <p role="alert" className="text-bad wrap-anywhere">{error}</p>}
      </CardBody>
    </Card>
  )
}

/** The two cards a reader starts from. */
export function SourceStart(props: ConnectProps) {
  return <Columns split="7:5"><ConnectSource {...props} /><TransferKey /></Columns>
}
