import type { ReactNode } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import type { LocaleCode } from '../../../lib/types.ts'
import type { Entry } from './ops-actions.ts'
import { operationLabels } from './ops-labels.ts'

interface Props {
  locale: LocaleCode
  entry: Pick<Entry, 'metrics' | 'status'>
}

export function OpsLogReview({ locale, entry }: Props) {
  const { text, metrics: labels } = operationLabels(locale)
  const m = entry.metrics
  if (entry.status === 'unavailable') {
    return <p className="text-sm text-text-2">{text(
      'No usable log data. Check database access, the agent and journal retention before retrying.',
      'لا توجد سجلات متاحة للتحليل. تحقّق من الوصول إلى قاعدة البيانات وعمل الوكيل ومدة الاحتفاظ بسجل النظام، ثم أعد المحاولة.',
    )}</p>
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
        <span>{complete ? text('Full coverage', 'تغطية كاملة') : available
          ? text('Partial coverage', 'تغطية جزئية') : text('Unavailable', 'غير متاح')}</span>
        {complete && number(key + 'Rising') === 1 && <strong className="font-medium text-text">
          {text('Sharp increase', 'ارتفاع ملحوظ')}
        </strong>}
      </div>
      {available && <div className="flex flex-wrap gap-x-4 gap-y-2">{facts}</div>}
      {alert && <p className="font-medium text-text">{advice}</p>}
    </li>
  }

  return <div className="min-w-0 space-y-4 pt-2 text-sm text-text-2 [overflow-wrap:anywhere]">
    <div className="flex flex-wrap gap-x-4 gap-y-2">
      <strong className="font-medium text-text">{text('Hour before review', 'الساعة السابقة للمراجعة')}</strong>
      {fact('sourcesAvailable', text('Sources available', 'المصادر المتاحة'))}
      {fact('alerts', text('Sources with alerts', 'مصادر فيها تنبيهات'))}
    </div>
    <ul className="space-y-4">
      {source('audit', text('Audit log', 'سجل التدقيق'),
        text('Review repeated failures and access denials in the audit log.',
          'راجع الإخفاقات المتكررة وحالات رفض الوصول في سجل التدقيق.'), <>
        {fact('events')}{fact('failed')}{fact('denied')}{fact('failingActions')}{fact('largestFailureGroup')}
        {m.auditCoverage === 2 && <>
          {fact('previousFailed', text('Failures in prior hour', 'الإخفاقات في الساعة الأسبق'))}
          {fact('previousDenied', text('Denials in prior hour', 'حالات الرفض في الساعة الأسبق'))}
        </>}
      </>)}
      {source('login', text('Sign-ins', 'محاولات الدخول'),
        text('Check sign-in failures and lockouts before changing access rules.',
          'راجع محاولات الدخول الفاشلة وحالات قفل الحسابات قبل تعديل قواعد الوصول.'), <>
        {fact('attempts')}{fact('failedLogins')}
        {m.loginCoverage === 2 && fact('previousFailedLogins', text('Failures in prior hour', 'الإخفاقات في الساعة الأسبق'))}
      </>)}
      {source('journal', text('System journal', 'سجل النظام'),
        text('Check critical events and the affected services on the server.',
          'راجع الأحداث الحرجة وحالة الخدمات المتأثرة على الخادم.'), <>
        {fact('journalErrors', text('Errors', 'الأخطاء'))}
        {fact('criticalErrors', text('Critical or higher', 'حرجة أو أشد'))}
        {m.journalCoverage === 2 && fact('previousJournalErrors', text('Errors in prior hour', 'الأخطاء في الساعة الأسبق'))}
        {fact('kernelErrors', text('Kernel', 'النواة'))}
        {fact('panelErrors', text('Panel', 'اللوحة'))}
        {fact('webErrors', text('Web', 'الويب'))}
        {fact('databaseErrors', text('Database', 'قاعدة البيانات'))}
        {fact('mailErrors', text('Mail', 'البريد'))}
        {fact('dnsErrors', <Bdi>DNS</Bdi>)}
        {fact('sshErrors', <Bdi>SSH</Bdi>)}
      </>)}
    </ul>
    {m.sourcesComplete !== 3 && <p>{text(
      'Incomplete sources show observed counts only. Check access and retention before comparing hours.',
      'تعرض المصادر غير المكتملة الأعداد المرصودة فقط. تحقّق من صلاحيات القراءة ومدة الاحتفاظ بالسجلات قبل مقارنة الساعتين.',
    )}</p>}
  </div>
}
