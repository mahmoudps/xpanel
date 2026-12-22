import { useState, type FormEvent } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardHeader,
  ConfirmDialog,
  Dialog,
  ErrorState,
  Field,
  Input,
  useToast,
} from '../../../components/index.ts'
import { apiDelete, apiPost, apiPut } from '../../../lib/api-client.ts'
import { describeApiError, useSecurityText } from './i18n.ts'

const ROUTE = '/api/firewall/staged'
const MAX_IMPORT_BYTES = 1024 * 1024

interface DraftRule {
  readonly id: string
  readonly kind: string
  readonly action: string
  readonly protocol: string | null
  readonly port: string | null
  readonly source: string | null
  readonly list: string | null
}

/** Rules that wait for review; the server keeps the current ones until they are applied. */
export interface StagedRules {
  readonly stale: boolean
  readonly updatedAt: string
  readonly actor: string
  readonly rules: readonly DraftRule[]
  readonly diff: { readonly added: readonly string[]; readonly removed: readonly string[]; readonly changed: readonly string[] }
}

const ruleText = (rule: DraftRule) =>
  [rule.action, rule.kind, rule.protocol, rule.port, rule.list && `@${rule.list}`, rule.source].filter(Boolean).join(' ')

export function StagedRulesCard({ staged, revision, locked, onChanged }: {
  readonly staged: StagedRules
  readonly revision: string
  readonly locked: boolean
  readonly onChanged: () => Promise<void>
}) {
  const { locale, text, formatNum, formatTs } = useSecurityText()
  const { pushToast } = useToast()
  const [applying, setApplying] = useState(false)
  const [busy, setBusy] = useState(false)
  const { added, removed, changed } = staged.diff
  const listed = staged.rules.filter(rule => added.includes(rule.id) || changed.includes(rule.id))

  const discard = async () => {
    if (busy) return
    setBusy(true)
    try {
      await apiDelete(ROUTE)
      await onChanged()
    } catch (err) {
      pushToast({ tone: 'bad', title: describeApiError(err, locale).message })
    } finally {
      setBusy(false)
    }
  }

  return (
    <Card>
      <CardHeader
        title={text('Rules waiting for review', 'قواعد بانتظار المراجعة')}
        subtitle={<><Bdi>{staged.actor}</Bdi> · <Bdi>{formatTs(staged.updatedAt)}</Bdi></>}
        actions={
          <div className="flex flex-wrap gap-2">
            <Button variant="secondary" loading={busy} onClick={() => void discard()}>{text('Discard', 'تجاهل')}</Button>
            <Button variant="primary" disabled={locked || staged.stale || busy} onClick={() => setApplying(true)}>{text('Apply rules', 'تطبيق القواعد')}</Button>
          </div>
        }
      />
      <CardBody className="space-y-4">
        <p>
          {text('{added} added, {changed} changed, {removed} removed', '{added} مضافة، {changed} معدّلة، {removed} محذوفة', {
            added: formatNum(added.length),
            changed: formatNum(changed.length),
            removed: formatNum(removed.length),
          })}
        </p>
        {staged.stale && <ErrorState tone="warn" message={text('The active rules changed after this file was imported. Import it again.', 'تغيّرت القواعد النشطة بعد استيراد هذا الملف. استورده مجددًا.')} />}
        {listed.length > 0 && (
          <ul className="max-h-60 space-y-1 overflow-y-auto" tabIndex={0} aria-label={text('New and changed rules', 'القواعد الجديدة والمعدّلة')}>
            {listed.map(rule => <li key={rule.id}><Bdi className="font-mono text-[13px] wrap-anywhere">{ruleText(rule)}</Bdi></li>)}
          </ul>
        )}
      </CardBody>
      <ConfirmDialog
        targetLabel={listed.map(ruleText).join('\n')}
        reversible
        open={applying}
        onOpenChange={setApplying}
        title={text('Apply the reviewed rules', 'تطبيق القواعد المراجَعة')}
        description={text('They replace all current rules. The server returns to the current rules unless you confirm the connection in time.', 'تحل محل كل القواعد الحالية. يعود الخادم إلى القواعد الحالية ما لم تؤكّد الاتصال في الوقت المحدد.')}
        destructive
        onConfirm={async () => {
          await apiPost(`${ROUTE}/apply`, { expectedRevision: revision })
          await onChanged()
        }}
      />
    </Card>
  )
}

export function FirewallImportDialog({ open, onOpenChange, revision, onChanged }: {
  readonly open: boolean
  readonly onOpenChange: (open: boolean) => void
  readonly revision: string
  readonly onChanged: () => Promise<void>
}) {
  const { locale, t, text } = useSecurityText()
  const [file, setFile] = useState<File | null>(null)
  const [busy, setBusy] = useState(false)
  const [problem, setProblem] = useState<string | null>(null)

  const close = () => {
    onOpenChange(false)
    setFile(null)
    setProblem(null)
  }
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    if (!file || busy) return
    if (file.size > MAX_IMPORT_BYTES) {
      setProblem(text('The file is larger than 1 MiB.', 'الملف أكبر من 1 ميبيبايت.'))
      return
    }
    setBusy(true)
    setProblem(null)
    try {
      await apiPut(ROUTE, { document: await file.text(), expectedRevision: revision })
      await onChanged()
      close()
    } catch (err) {
      setProblem(describeApiError(err, locale).message)
    } finally {
      setBusy(false)
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => { if (!next) close() }}
      busy={busy}
      title={text('Import firewall rules', 'استيراد قواعد جدار الحماية')}
      description={text('The rules wait for your review; nothing changes until you apply them.', 'تنتظر القواعد مراجعتك؛ لا يتغير شيء حتى تطبّقها.')}
      footer={
        <>
          <Button variant="secondary" disabled={busy} onClick={close}>{t('common.cancel')}</Button>
          <Button type="submit" form="firewall-import-form" variant="primary" loading={busy} disabled={!file}>{text('Review rules', 'مراجعة القواعد')}</Button>
        </>
      }
    >
      <form id="firewall-import-form" className="ds-form" onSubmit={event => void submit(event)}>
        {problem && <ErrorState message={problem} />}
        <Field label={text('xPanel firewall export (JSON)', 'ملف تصدير جدار حماية xPanel ‏(JSON)')} required>
          {({ id }) => <Input id={id} type="file" accept="application/json,.json" onChange={event => setFile(event.target.files?.[0] ?? null)} />}
        </Field>
      </form>
    </Dialog>
  )
}
