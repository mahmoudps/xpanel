import { useState } from 'react'
import { Bdi, Button, Dialog, ErrorState, Field, Skeleton } from '../../../../components/index.ts'
import { apiGet, apiPut } from '../../../../lib/api-client.ts'
import { useLiveResource } from '../../../../lib/live-resource.ts'
import { describeApiError, useSecurityText } from '../i18n.ts'
import '../messages.ts'
import { useChange } from '../protection/change.ts'

const PATH = '/api/server/sec/cleaner/rules'

interface RulesView {
  readonly revision: string
  readonly policy: { readonly rules: string }
  /** What the saved rules are called. */
  readonly names: readonly string[]
  /** Whether the program that reads files with them is on the server. */
  readonly available: boolean
}

/** The administrator's own YARA rules, as text. */
export function OwnRules({ onClose }: { readonly onClose: () => void }) {
  const { t, locale } = useSecurityText()
  const { data, error, reload } = useLiveResource(signal => apiGet<RulesView>(PATH, { signal }), { everyMs: null })
  const { saving, change } = useChange(reload)
  const [typed, setTyped] = useState<string | null>(null)
  const rules = typed ?? data?.policy.rules ?? ''
  const save = async () => {
    if (await change(() => apiPut(PATH, { policy: { rules }, expectedRevision: data?.revision }), t('xwhmSecurity.cleaner.rulesSaved'))) onClose()
  }
  return (
    <Dialog open onOpenChange={open => { if (!open) onClose() }} busy={saving}
      title={t('xwhmSecurity.cleaner.ownRules')} description={t('xwhmSecurity.cleaner.ownRulesHint')}
      footer={<>
        <Button variant="secondary" disabled={saving} onClick={onClose}>{t('common.cancel')}</Button>
        <Button variant="primary" loading={saving} disabled={!data?.available || typed === null} onClick={() => void save()}>{t('xwhmSecurity.common.saveChanges')}</Button>
      </>}>
      {!data ? error ? <ErrorState message={describeApiError(error, locale).message} onRetry={() => void reload()} /> : <Skeleton heightClass="h-60" />
        : !data.available ? <p className="text-[14px] leading-(--ds-lh-14) text-text-2">{t('xwhmSecurity.cleaner.rulesUnavailable')}</p>
        : (
            <div className="space-y-4">
              <Field label={t('xwhmSecurity.cleaner.rulesText')} hint={data.names.length ? undefined : t('xwhmSecurity.cleaner.rulesNone')}>
                {field => (
                  <textarea id={field.id} aria-describedby={field.describedBy} rows={14} dir="ltr" spellCheck={false} className="ds-input font-mono" value={rules}
                    onChange={event => setTyped(event.target.value)} />
                )}
              </Field>
              {data.names.length > 0 && (
                <p className="text-[13px] leading-(--ds-lh-13) text-text-2">
                  {t('xwhmSecurity.cleaner.rulesNow', { count: data.names.length })} <Bdi className="font-mono wrap-anywhere">{data.names.join(', ')}</Bdi>
                </p>
              )}
            </div>
          )}
    </Dialog>
  )
}
