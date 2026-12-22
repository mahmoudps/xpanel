import { useState } from 'react'
import { Bdi, Button, Dialog, ErrorState, Field, Select, Skeleton, useToast } from '../../../components/index.ts'
import { apiDelete, apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatBytes, toAsciiDigits } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { extractErrorMessage, type AccountRecord } from './shared.tsx'
import './messages.ts'

export interface HomeMoveView {
  readonly home: string
  readonly movingTo: string | null
  readonly running: boolean
  readonly roots: readonly { readonly path: string; readonly availableKb: number | null; readonly current: boolean }[]
}

export interface HomeMoveDialogProps {
  readonly account: Pick<AccountRecord, 'id' | 'username'>
  readonly onClose: () => void
  readonly onChanged: () => Promise<void> | void
}

/** Moves an account's home directory to another home root of the server. */
export function HomeMoveDialog({ account, onClose, onChanged }: HomeMoveDialogProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const route = `/api/accounts/${account.id}/rearrange`
  const { data, error: loadError, reload } = useLiveResource(signal => apiGet<HomeMoveView>(route, { signal }), { topics: ['state', 'job'], deps: [route] })
  const [root, setRoot] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const others = data?.roots.filter(item => !item.current) ?? []
  const interrupted = Boolean(data?.movingTo) && !data?.running
  // The account is back, but the job still removes the home it copied from.
  const finishing = Boolean(data?.running) && !data?.movingTo

  const run = async (change: () => Promise<string>) => {
    setBusy(true)
    setError(null)
    try {
      pushToast({ tone: 'ok', title: await change() })
      await Promise.all([reload(), onChanged()])
    } catch (err) {
      setError(extractErrorMessage(err, locale))
    } finally {
      setBusy(false)
    }
  }
  const move = () => run(async () => {
    await apiPost(route, { root })
    return translate(locale, 'xwhmAccounts.homeMoveDialog.moveStarted')
  })
  const settle = () => run(async () => {
    const { outcome } = await apiDelete<{ outcome: 'finished' | 'cancelled' }>(route)
    return outcome === 'finished'
      ? translate(locale, 'xwhmAccounts.homeMoveDialog.moveFinished')
      : translate(locale, 'xwhmAccounts.homeMoveDialog.accountBackOldHome')
  })

  const problem = error ?? (loadError && !data ? extractErrorMessage(loadError, locale) : null)
  return (
    <Dialog
      open
      onOpenChange={(open) => { if (!open) onClose() }}
      busy={busy}
      title={translate(locale, 'xwhmAccounts.common.moveHomeDirectory')}
      description={translate(locale, 'xwhmAccounts.homeMoveDialog.accountSuspendedMailWaitsUntil')}
      footer={
        <>
          <Button variant="secondary" disabled={busy} onClick={onClose}>{t('common.close')}</Button>
          {interrupted ? (
            <Button variant="primary" loading={busy} onClick={() => void settle()}>{translate(locale, 'xwhmAccounts.homeMoveDialog.settleMove')}</Button>
          ) : !data?.movingTo && !finishing && others.length > 0 && (
            <Button variant="primary" loading={busy} disabled={!root} onClick={() => void move()}>
              {translate(locale, 'xwhmAccounts.homeMoveDialog.move')}
            </Button>
          )}
        </>
      }
    >
      <div className="ds-form">
        {problem && <ErrorState message={problem.message} unknownOutcome={problem.unknownOutcome} />}
        {!data && !problem && <Skeleton heightClass="h-24" />}
        {data && (
          <p className="text-[14px] leading-(--ds-lh-14) text-text">
            {translate(locale, 'xwhmAccounts.homeMoveDialog.currentHome')}: <Bdi className="font-mono">{data.home}</Bdi>
          </p>
        )}
        {data?.movingTo ? (
          <p role="status" className="text-[14px] leading-(--ds-lh-14) text-text">
            {interrupted
              ? translate(locale, 'xwhmAccounts.homeMoveDialog.moveInterruptedSettleFinishBring')
              : translate(locale, 'xwhmAccounts.homeMoveDialog.moving')}{' '}
            <Bdi className="font-mono">{data.movingTo}</Bdi>
          </p>
        ) : finishing ? (
          <p role="status" className="text-[14px] leading-(--ds-lh-14) text-text">
            {translate(locale, 'xwhmAccounts.homeMoveDialog.lastMoveFinishingAnotherMove')}
          </p>
        ) : data && (others.length === 0 ? (
          <p className="text-[14px] leading-(--ds-lh-14) text-muted">
            {translate(locale, 'xwhmAccounts.homeMoveDialog.serverHasNoOtherHome')} <Bdi className="font-mono">/home2</Bdi>.
          </p>
        ) : (
          <>
            <Field label={translate(locale, 'xwhmAccounts.homeMoveDialog.moveLabel')} required>
              {({ id }) => (
                <Select
                  id={id}
                  value={root}
                  onValueChange={setRoot}
                  options={[
                    { value: '', label: translate(locale, 'xwhmAccounts.homeMoveDialog.chooseHomeRoot') },
                    ...others.map(item => ({
                      value: item.path,
                      label: toAsciiDigits(item.availableKb === null
                        ? item.path
                        : `\u2068${item.path}\u2069 (\u2068${formatBytes(item.availableKb * 1024, locale)}\u2069 ${translate(locale, 'xwhmAccounts.homeMoveDialog.free')})`),
                    })),
                  ]}
                />
              )}
            </Field>
          </>
        ))}
      </div>
    </Dialog>
  )
}
