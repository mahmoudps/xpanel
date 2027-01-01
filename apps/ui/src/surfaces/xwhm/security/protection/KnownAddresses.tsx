import { ExternalLink, Link2, RefreshCw } from 'lucide-react'
import { useId, useState } from 'react'
import {
  Bdi, Button, Card, CodeBlock, DataTable, Dialog, ErrorState, Field, Form, Input, OptionCards, Segmented, Skeleton, useForm,
  type DataTableColumn,
} from '../../../../components/index.ts'
import { apiGet, apiPost, apiPut } from '../../../../lib/api-client.ts'
import { useLiveResource } from '../../../../lib/live-resource.ts'
import { describeApiError, useSecurityText } from '../i18n.ts'
import '../messages.ts'
import { useChange } from './change.ts'
import type { WatchMode } from './Outgoing.tsx'

type SourceId = 'spamhaus' | 'blocklist_de' | 'cins' | 'linked' | 'crowdsec'

interface Source {
  readonly id: SourceId
  readonly maker: string | null
  readonly terms: string | null
  readonly mode: WatchMode
  readonly entries: number
  readonly fetchedAt: string | null
  readonly made: string | null
  readonly note: string | null
  readonly error: string | null
  readonly readyAt: string | null
  readonly hits: number
}

interface KnownPolicy {
  readonly sources: Readonly<Partial<Record<SourceId, WatchMode>>>
  readonly signInPorts: boolean
  readonly crowdsecUrl: string
}

export interface KnownView {
  readonly revision: string
  readonly policy: KnownPolicy
  readonly sources: readonly Source[]
  readonly linkedServers: readonly { readonly server: string; readonly bans: number }[]
  readonly crowdsecKeySaved: boolean
  readonly observedAt: string
}

const PATH = '/api/server/sec/bad-addresses'
const COMMAND = 'cscli bouncers add xpanel'

export const useKnown = () => useLiveResource(signal => apiGet<KnownView>(PATH, { signal }), { everyMs: 30_000 })

/** Addresses others found to be bad: where they come from and what happens to them here. */
export function KnownAddresses({ known }: { readonly known: ReturnType<typeof useKnown> }) {
  const { t, locale, formatNum, formatTs } = useSecurityText()
  const { data, error, reload } = known
  const { saving, change } = useChange(reload)
  const [linking, setLinking] = useState(false)
  if (!data) return error ? <ErrorState message={describeApiError(error, locale).message} onRetry={() => void reload()} /> : <Skeleton heightClass="h-80" />

  const { policy } = data
  const save = (next: Partial<KnownPolicy>) => change(
    () => apiPut(PATH, { policy: { ...policy, ...next }, expectedRevision: data.revision }), t('xwhmSecurity.protection.knownSaved'))
  const about: Readonly<Record<SourceId, readonly [name: string, what: string]>> = {
    spamhaus: ['Spamhaus DROP', t('xwhmSecurity.protection.aboutSpamhaus')],
    blocklist_de: ['blocklist.de', t('xwhmSecurity.protection.aboutBlocklistDe')],
    cins: ['CINS Army', t('xwhmSecurity.protection.aboutCins')],
    linked: [t('xwhmSecurity.protection.linkedServers'), t('xwhmSecurity.protection.aboutLinked')],
    crowdsec: ['CrowdSec', t('xwhmSecurity.protection.aboutCrowdsec')],
  }
  const needsKey = (row: Source) => row.id === 'crowdsec' && !data.crowdsecKeySaved
  const waits = (row: Source) => row.mode !== 'block' && (row.readyAt === null || row.readyAt > data.observedAt)
  const columns: readonly DataTableColumn<Source>[] = [
    {
      id: 'source', header: t('xwhmSecurity.protection.source'), mobileRole: 'primary',
      cell: row => (
        <div className="min-w-52 space-y-1 max-sm:min-w-0">
          <Bdi className="font-semibold text-text">{about[row.id][0]}</Bdi>
          <p className="text-[13px] leading-(--ds-lh-13) font-normal text-text-2">{about[row.id][1]}</p>
          {row.error && <p className="text-[13px] leading-(--ds-lh-13) font-normal text-bad">{t('xwhmSecurity.protection.notFetched')} {row.error}</p>}
          {row.note && <p className="text-[12px] leading-(--ds-lh-12) font-normal text-muted"><Bdi>{row.note}</Bdi></p>}
          {row.terms && (
            <a className="inline-flex items-center gap-1 text-[13px] leading-(--ds-lh-13) font-normal text-accent hover:underline" href={row.terms} target="_blank" rel="noopener noreferrer">
              {t('xwhmSecurity.protection.termsOfMaker', { maker: row.maker ?? '' })}<ExternalLink className="size-3.5" aria-hidden="true" />
            </a>
          )}
        </div>
      ),
    },
    {
      id: 'entries', header: t('xwhmSecurity.protection.addresses'), numeric: true, mobileRole: 'metric', phone: 'under', phoneLabel: true,
      cell: row => row.mode === 'off' ? '—' : formatNum(row.entries),
    },
    {
      id: 'hits', header: t('xwhmSecurity.protection.connections'), numeric: true, mobileRole: 'metric', phone: 'under', phoneLabel: true,
      cell: row => row.mode === 'off' ? '—' : formatNum(row.hits),
    },
    {
      id: 'updated', header: t('xwhmSecurity.protection.updated'), mobileRole: 'detail', phone: 'under', phoneLabel: true,
      cell: row => <Bdi className="whitespace-nowrap">{formatTs(row.made ?? row.fetchedAt)}</Bdi>,
    },
    {
      id: 'mode', header: t('xwhmSecurity.protection.countryMode'), mobileRole: 'detail',
      cell: row => (
        <div className="flex flex-col items-start gap-2">
          <Segmented<WatchMode> label={t('xwhmSecurity.protection.modeOfSource', { source: about[row.id][0] })} value={row.mode} disabled={saving}
            onChange={mode => void save({ sources: { ...policy.sources, [row.id]: mode } })}
            options={[
              { value: 'off', label: t('xwhmSecurity.protection.siteOff'), off: true },
              { value: 'watch', label: t('xwhmSecurity.protection.siteWatch'), disabled: needsKey(row) },
              { value: 'block', label: t('xwhmSecurity.protection.block'), disabled: waits(row) },
            ]} />
          {row.maker !== null && row.mode !== 'off' && (
            <Button variant="secondary" size="sm" disabled={saving} leadingIcon={<RefreshCw className="size-4" aria-hidden="true" />}
              onClick={() => void change(() => apiPost(`${PATH}/fetch`, { list: row.id }), t('xwhmSecurity.protection.listFetched'))}>
              {t('xwhmSecurity.protection.fetchNow')}
            </Button>
          )}
          {row.id === 'crowdsec' && (
            <Button variant="secondary" size="sm" disabled={saving} leadingIcon={<Link2 className="size-4" aria-hidden="true" />} onClick={() => setLinking(true)}>
              {needsKey(row) ? t('xwhmSecurity.protection.linkCrowdsec') : t('xwhmSecurity.protection.changeKey')}
            </Button>
          )}
          {row.mode === 'watch' && row.readyAt && waits(row) && (
            <p className="text-[13px] leading-(--ds-lh-13) text-text-2">{t('xwhmSecurity.protection.canBlockFrom')} <Bdi className="whitespace-nowrap">{formatTs(row.readyAt)}</Bdi></p>
          )}
        </div>
      ),
    },
  ]

  return (
    <div className="space-y-6">
      <DataTable rows={data.sources} columns={columns} getRowId={row => row.id} getRowLabel={row => about[row.id][0]} searchable={false} />
      <Card>
        <OptionCards inRow legend={t('xwhmSecurity.protection.whereRefused')} value={policy.signInPorts ? 'every' : 'spare'} disabled={saving}
          onChange={where => void save({ signInPorts: where === 'every' })}
          options={[
            { value: 'spare', title: t('xwhmSecurity.protection.spareWayIn'), note: t('xwhmSecurity.protection.spareWayInHint') },
            { value: 'every', title: t('xwhmSecurity.protection.everyPort'), note: t('xwhmSecurity.protection.closeWayInHint') },
          ]} />
      </Card>
      {linking && <CrowdsecDialog data={data} saving={saving} change={change} onClose={() => setLinking(false)} />}
    </div>
  )
}

/** The key and the place of a CrowdSec that already runs. */
function CrowdsecDialog({ data, saving, change, onClose }: {
  readonly data: KnownView
  readonly saving: boolean
  readonly change: ReturnType<typeof useChange>['change']
  readonly onClose: () => void
}) {
  const { t } = useSecurityText()
  const id = useId()
  const form = useForm()
  const [url, setUrl] = useState(data.policy.crowdsecUrl)
  const [key, setKey] = useState('')
  return (
    <Dialog open onOpenChange={open => { if (!open) onClose() }} busy={saving} title={t('xwhmSecurity.protection.linkCrowdsec')}
      description={t('xwhmSecurity.protection.linkCrowdsecHint')}
      footer={<>
        <Button variant="secondary" disabled={saving} onClick={onClose}>{t('common.cancel')}</Button>
        <Button variant="primary" type="submit" form={id} loading={saving}>{t('xwhmSecurity.protection.link')}</Button>
      </>}>
      <Form id={id} form={form} onSubmit={event => {
        event.preventDefault()
        void change(() => apiPost(`${PATH}/crowdsec`, { key: key.trim(), url: url.trim() }), t('xwhmSecurity.protection.crowdsecLinked'))
          .then(done => { if (done) onClose() })
      }}>
        <div className="ds-form">
          <CodeBlock title={t('xwhmSecurity.protection.crowdsecCommand')} code={COMMAND} />
          <Field label={t('xwhmSecurity.protection.crowdsecKey')} required hint={data.crowdsecKeySaved ? t('xwhmSecurity.protection.crowdsecKeyKept') : undefined}>
            {field => <Input id={field.id} type="password" value={key} onChange={event => setKey(event.target.value)} technicalLtr autoComplete="off" />}
          </Field>
          <Field label={t('xwhmSecurity.protection.crowdsecAddress')} required hint={t('xwhmSecurity.protection.crowdsecAddressHint')}>
            {field => <Input id={field.id} value={url} onChange={event => setUrl(event.target.value)} technicalLtr autoComplete="off" />}
          </Field>
        </div>
      </Form>
    </Dialog>
  )
}
