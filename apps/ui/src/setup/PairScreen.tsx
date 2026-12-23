import { KeyRound } from 'lucide-react'
import { useState } from 'react'
import { Button } from '../components/Button.tsx'
import { Card } from '../components/Card.tsx'
import { Field } from '../components/Field.tsx'
import { Input } from '../components/Input.tsx'
import { loadNamespace, useI18n } from '../lib/i18n.tsx'
import { setupApi, SetupError } from './api.ts'

await loadNamespace('setup')

/** The page is open to the network before the server has an owner: only the code in the terminal opens it. */
export function PairScreen({ onPaired }: { readonly onPaired: () => Promise<void> }) {
  const { t } = useI18n()
  const [code, setCode] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [sending, setSending] = useState(false)
  return (
    <Card className="mx-auto max-w-lg">
      <span className="inline-flex size-12 items-center justify-center rounded-pill bg-accent-soft text-accent"><KeyRound className="size-6" aria-hidden="true" /></span>
      <h2 className="mt-4 text-[26px] leading-(--ds-lh-26) font-bold text-balance">{t('setup.pair.title')}</h2>
      <p className="mt-2 text-[14px] leading-(--ds-lh-14) text-text-2">{t('setup.pair.text')}</p>
      <form
        noValidate
        className="mt-6 space-y-6"
        onSubmit={event => {
          event.preventDefault()
          if (sending) return
          if (!code.trim()) { setError(t('setup.pair.missing')); return }
          setSending(true)
          setupApi.pair(code.trim()).then(onPaired, (reason: unknown) => {
            setError(t(reason instanceof SetupError && reason.code === 'code_wrong' ? 'setup.pair.wrong' : 'setup.refusals.unread'))
          }).finally(() => setSending(false))
        }}
      >
        <Field label={t('setup.pair.code')} hint={t('setup.pair.hint')} error={error} required>
          {({ id, describedBy, invalid }) => (
            <Input id={id} aria-describedby={describedBy} aria-invalid={invalid} technicalLtr authSize autoFocus autoComplete="one-time-code" maxLength={9} value={code} onChange={event => { setCode(event.target.value.toUpperCase()); setError(null) }} className="text-center text-[20px] tracking-[0.2em]" placeholder="XXXX-XXXX" />
          )}
        </Field>
        <Button type="submit" variant="primary" size="lg" loading={sending} className="w-full justify-center">{t('setup.pair.open')}</Button>
      </form>
    </Card>
  )
}
