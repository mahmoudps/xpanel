import { Download, KeyRound } from 'lucide-react'
import { useState } from 'react'
import { Bdi, Button, Card, CardBody, CardHeader, CodeBlock, useToast } from '../../../components/index.ts'
import { apiPost } from '../../../lib/api-client.ts'
import { downloadTextFile } from '../../../lib/download.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { extractErrorInfo } from './shared.tsx'
import './messages.ts'

/** What a monitor needs to read the metrics: a key for them alone, and the settings of Prometheus and Zabbix. */
export function MonitorConnection({ path, scope }: { readonly path: string; readonly scope: string }) {
  const { locale } = useI18n()
  const { pushToast } = useToast()
  const [secret, setSecret] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const origin = typeof window === 'undefined' ? '' : window.location.origin
  const [scheme, host = ''] = origin.split('://')
  const key = secret ?? translate(locale, 'xwhmServer.monitorConnection.keyHere')
  const scrape = [
    'scrape_configs:',
    '  - job_name: xpanel',
    '    scrape_interval: 1m',
    `    scheme: ${scheme}`,
    `    metrics_path: ${path}`,
    '    authorization:',
    `      credentials: "${key}"`,
    '    static_configs:',
    `      - targets: ["${host}"]`,
  ].join('\n')
  const create = async () => {
    setBusy(true)
    try {
      const { secret: made } = await apiPost<{ secret: string }>('/api/auth/api-tokens', { name: 'Monitoring', scopes: [scope], expiresInDays: 365 })
      setSecret(made)
    } catch (err) {
      const { message, unknownOutcome } = extractErrorInfo(err, locale)
      pushToast({ tone: unknownOutcome ? 'warn' : 'bad', title: translate(locale, 'xwhmServer.monitorConnection.keyNotMade'), description: message })
    } finally {
      setBusy(false)
    }
  }
  const download = async () => {
    const { default: template } = await import('./xpanel-zabbix.yaml?raw')
    downloadTextFile(template, 'xpanel-zabbix.yaml', 'application/yaml;charset=utf-8')
  }
  return (
    <Card>
      <CardHeader title={translate(locale, 'xwhmServer.monitorConnection.title')} subtitle={translate(locale, 'xwhmServer.monitorConnection.subtitle')} />
      <CardBody className="space-y-6">
        <section className="space-y-3">
          <h3 className="text-[14px] leading-(--ds-lh-14) font-semibold text-text">{translate(locale, 'xwhmServer.monitorConnection.key')}</h3>
          <p className="text-[14px] leading-(--ds-lh-14) text-text-2">{translate(locale, 'xwhmServer.monitorConnection.keyHint')}</p>
          {secret
            ? <CodeBlock title={translate(locale, 'xwhmServer.monitorConnection.keyOnce')} wrap code={secret} />
            : <Button variant="secondary" loading={busy} leadingIcon={<KeyRound className="size-4" aria-hidden="true" />} onClick={() => void create()}>{translate(locale, 'xwhmServer.monitorConnection.makeKey')}</Button>}
        </section>
        <section className="space-y-3">
          <h3 className="text-[14px] leading-(--ds-lh-14) font-semibold text-text">Prometheus</h3>
          <CodeBlock title="prometheus.yml" language="yaml" code={scrape} />
        </section>
        <section className="space-y-3">
          <h3 className="text-[14px] leading-(--ds-lh-14) font-semibold text-text">Zabbix</h3>
          <p className="text-[14px] leading-(--ds-lh-14) text-text-2">{translate(locale, 'xwhmServer.monitorConnection.zabbixHint')}</p>
          <dl className="grid gap-4 text-[14px] leading-(--ds-lh-14) @min-[28rem]:grid-cols-2">
            <div className="min-w-0 space-y-1"><dt><Bdi className="font-mono text-text-2">{'{$XPANEL.URL}'}</Bdi></dt><dd><Bdi className="font-mono wrap-anywhere">{origin}</Bdi></dd></div>
            <div className="min-w-0 space-y-1"><dt><Bdi className="font-mono text-text-2">{'{$XPANEL.KEY}'}</Bdi></dt><dd>{translate(locale, 'xwhmServer.monitorConnection.keyAbove')}</dd></div>
          </dl>
          <Button variant="secondary" leadingIcon={<Download className="size-4" aria-hidden="true" />} onClick={() => void download()}>{translate(locale, 'xwhmServer.monitorConnection.downloadTemplate')}</Button>
        </section>
      </CardBody>
    </Card>
  )
}
