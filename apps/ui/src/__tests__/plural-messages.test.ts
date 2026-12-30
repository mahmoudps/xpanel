import { beforeAll, describe, expect, it } from 'vitest'
import { formatNumber } from '../lib/formatters.ts'
import { loadNamespace, translate } from '../lib/i18n.tsx'
import { replacePlurals } from '../lib/plural-messages.ts'
import type { LocaleCode } from '../lib/types.ts'

const plans = (locale: LocaleCode, count: string | number) =>
  translate(locale, 'xwhmAccounts.featureLists.assignedplanscountPlans', { assignedPlansCount: count })

describe('counted messages', () => {
  beforeAll(() => Promise.all(['xwhmAccounts', 'xwhmMonitoring', 'xmailMail'].map(loadNamespace)))

  it('name one of a thing in the singular', () => {
    expect([0, 1, 2, 21].map(count => plans('en', count))).toEqual(['0 plans', '1 plan', '2 plans', '21 plans'])
  })

  it('use every Arabic form, with ASCII digits', () => {
    expect([0, 1, 2, 3, 11, 100].map(count => plans('ar', count)))
      .toEqual(['لا خطط', 'خطة واحدة', 'خطتان', '3 خطط', '11 خطة', '100 خطة'])
  })

  it('read a formatted count and keep its format', () => {
    expect(plans('en', formatNumber(1204, 'en'))).toBe('1,204 plans')
    expect(plans('ar', formatNumber(1204, 'ar'))).toBe('1,204 خطط')
    expect(plans('ar', '—')).toBe('— خطة')
  })

  it('fill the other values of the message and leave a # outside the plural alone', () => {
    expect(replacePlurals('Generation #{id}: {files, plural, one {# file} other {# files}}', (_name, forms) => (forms.get('other') ?? '').replace('#', '3')))
      .toBe('Generation #{id}: 3 files')
    expect(translate('ar', 'xmailMail.moveBulkSuccess', { count: 2, folder: 'الأرشيف' })).toBe('تم نقل رسالتين إلى الأرشيف.')
  })
})
