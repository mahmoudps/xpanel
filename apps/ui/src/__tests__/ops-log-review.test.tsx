import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
import { OpsLogReview } from '../surfaces/xwhm/monitoring/OpsLogReview.tsx'

function render(locale: 'ar' | 'en', metrics: Record<string, number>, status = 'completed') {
  return renderToStaticMarkup(<OpsLogReview locale={locale} entry={{ status, metrics }} />)
}

describe('Operations log review', () => {
  it('uses the comparison and advice for covered sources only', () => {
    const data = {
      auditCoverage: 2, auditRising: 1, auditAlert: 1, previousFailed: 2, failed: 5, previousDenied: 0,
      loginCoverage: 1, loginRising: 1, loginAlert: 1, failedLogins: 12, previousFailedLogins: 99,
      journalCoverage: 0, journalErrors: 888, journalAlert: 1, unknown: 999,
    }
    const html = render('en', data)
    expect(html).toContain('Full coverage')
    expect(html).toContain('Partial coverage')
    expect(html).toContain('Unavailable')
    expect(html.match(/Sharp increase/g)).toHaveLength(1)
    expect(html).toContain('Review repeated failures')
    expect(html).toContain('Check sign-in failures')
    expect(html).not.toContain('Check critical events')
    expect(html).not.toMatch(/unknown|>99<|>888<|>999</)
    const ar = render('ar', data)
    expect(ar).toContain('تغطية جزئية')
    expect(ar).toContain('حالات قفل الحسابات')
    expect(ar).toContain('حالات الرفض في الساعة الأسبق')
    expect(ar).toMatch(/<bdi dir="ltr"[^>]*>12<\/bdi>/)
    expect(ar).not.toMatch(/[٠-٩]|Full coverage|Sharp increase/)
  })

  it('separates unavailable evidence from confirmed zeros', () => {
    const data = { sourcesComplete: 3, journalCoverage: 2, journalErrors: 0, criticalErrors: 0 }
    const quiet = render('en', data)
    expect(quiet).toMatch(/Errors <bdi dir="ltr"[^>]*>0<\/bdi>/)
    expect(quiet).not.toContain('Check critical events')
    const missing = render('ar', data, 'unavailable')
    expect(missing).toContain('لا توجد سجلات متاحة للتحليل')
    expect(missing).not.toContain('>0<')
  })
})
