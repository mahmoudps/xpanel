import type { ReactNode } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { translate } from '../../../lib/i18n.tsx'
import type { LocaleCode } from '../../../lib/types.ts'
import type { Entry } from './ops-actions.ts'
import { operationLabels } from './ops-labels.ts'
import './messages.ts'

interface Props {
  locale: LocaleCode
  entry: Pick<Entry, 'metrics' | 'status'>
}

export function OpsLogReview({ locale, entry }: Props) {
  const { metrics: labels } = operationLabels(locale)
  const m = entry.metrics
  if (entry.status === 'unavailable') {
    return <p className="text-sm text-text-2">{translate(locale, 'xwhmMonitoring.opsLogReview.noUsableLogDataCheck')}</p>
  }
  function number(key: string) {
    const n = m[key]
    return typeof n === 'number' && Number.isSafeInteger(n) && n >= 0 ? n : undefined
  }
  function fact(key: string, label: ReactNode = labels[key]) {
    const value = number(key)
    if (value === undefined) return null
    return <span>{label} <Bdi className="font-medium tabular-nums text-text">{value}</Bdi></span>
  }
  function source(key: 'audit' | 'login' | 'journal', name: string, advice: string, facts: ReactNode) {
    const coverage = number(key + 'Coverage')
    const complete = coverage === 2
    const available = complete || coverage === 1
    const alert = available && number(key + 'Alert') === 1
    return <li className="space-y-2">
      <div className="flex flex-wrap items-baseline gap-x-4 gap-y-2">
        <strong className="font-medium text-text">{name}</strong>
        <span>{complete ? translate(locale, 'xwhmMonitoring.opsLogReview.fullCoverage') : available
          ? translate(locale, 'xwhmMonitoring.opsLogReview.partialCoverage') : translate(locale, 'common.unavailable')}</span>
        {complete && number(key + 'Rising') === 1 && <strong className="font-medium text-text">
          {translate(locale, 'xwhmMonitoring.opsLogReview.sharpIncrease')}
        </strong>}
      </div>
      {available && <div className="flex flex-wrap gap-x-4 gap-y-2">{facts}</div>}
      {alert && <p className="font-medium text-text">{advice}</p>}
    </li>
  }

  return <div className="min-w-0 space-y-4 pt-2 text-sm text-text-2 [overflow-wrap:anywhere]">
    <div className="flex flex-wrap gap-x-4 gap-y-2">
      <strong className="font-medium text-text">{translate(locale, 'xwhmMonitoring.opsLogReview.hourBeforeReview')}</strong>
      {fact('sourcesAvailable', translate(locale, 'xwhmMonitoring.opsLogReview.sourcesAvailable'))}
      {fact('alerts', translate(locale, 'xwhmMonitoring.opsLogReview.sourcesAlerts'))}
    </div>
    <ul className="space-y-4">
      {source('audit', translate(locale, 'xwhmMonitoring.opsLogReview.auditLog'),
        translate(locale, 'xwhmMonitoring.opsLogReview.reviewRepeatedFailuresAccessDenials'), <>
        {fact('events')}{fact('failed')}{fact('denied')}{fact('failingActions')}{fact('largestFailureGroup')}
        {m.auditCoverage === 2 && <>
          {fact('previousFailed', translate(locale, 'xwhmMonitoring.opsLogReview.failuresPriorHour'))}
          {fact('previousDenied', translate(locale, 'xwhmMonitoring.opsLogReview.denialsPriorHour'))}
        </>}
      </>)}
      {source('login', translate(locale, 'xwhmMonitoring.opsLogReview.signins'),
        translate(locale, 'xwhmMonitoring.opsLogReview.checkSigninFailuresLockoutsBefore'), <>
        {fact('attempts')}{fact('failedLogins')}
        {m.loginCoverage === 2 && fact('previousFailedLogins', translate(locale, 'xwhmMonitoring.opsLogReview.failuresPriorHour'))}
      </>)}
      {source('journal', translate(locale, 'xwhmMonitoring.opsLogReview.systemJournal'),
        translate(locale, 'xwhmMonitoring.opsLogReview.checkCriticalEventsAffectedServices'), <>
        {fact('journalErrors', translate(locale, 'xwhmMonitoring.common.errors'))}
        {fact('criticalErrors', translate(locale, 'xwhmMonitoring.opsLogReview.criticalHigher'))}
        {m.journalCoverage === 2 && fact('previousJournalErrors', translate(locale, 'xwhmMonitoring.opsLogReview.errorsPriorHour'))}
        {fact('kernelErrors', translate(locale, 'xwhmMonitoring.opsLogReview.kernel'))}
        {fact('panelErrors', translate(locale, 'xwhmMonitoring.opsLogReview.panel'))}
        {fact('webErrors', translate(locale, 'xwhmMonitoring.opsLogReview.web'))}
        {fact('databaseErrors', translate(locale, 'xwhmMonitoring.opsLogReview.database'))}
        {fact('mailErrors', translate(locale, 'xwhmMonitoring.common.mail'))}
        {fact('dnsErrors', <Bdi>DNS</Bdi>)}
        {fact('sshErrors', <Bdi>SSH</Bdi>)}
      </>)}
    </ul>
    {m.sourcesComplete !== 3 && <p>{translate(locale, 'xwhmMonitoring.opsLogReview.incompleteSourcesShowObservedCounts')}</p>}
  </div>
}
