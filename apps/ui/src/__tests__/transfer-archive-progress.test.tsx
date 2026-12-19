import { renderToStaticMarkup } from 'react-dom/server'
import { expect, it } from 'vitest'
import {
  acknowledgedUpload,
  ArchiveState,
  ArchiveUploadProgress,
  checkArchiveReply,
} from '../surfaces/xwhm/server/TransferToolPage.tsx'

const id = '00000000-0000-4000-8000-000000000001'
const otherId = '00000000-0000-4000-8000-000000000002'
const receipt = (received: number, state: 'uploading' | 'inspecting' = 'uploading') => ({
  cpanelImport: { id, state }, received,
})

it('shows a measured share only while the server acknowledges partial upload bytes', () => {
  const render = (received: number) => renderToStaticMarkup(<ArchiveUploadProgress locale="ar" received={received} total={1000} />)
  expect(render(0)).toContain('جارٍ التحضير لرفع الأرشيف')
  expect(render(0)).not.toMatch(/%|<progress/)
  const partial = render(acknowledgedUpload(receipt(250), id, 250, 1000))
  expect(partial).toContain('aria-label="رفع الأرشيف"')
  expect(partial).toContain('max="1000"')
  expect(partial).toContain('value="250"')
  expect(partial).toContain('<bdi dir="ltr">')
  expect(partial).toContain('25%')
  expect(render(999)).toContain('99%')
  expect(render(acknowledgedUpload(receipt(1000, 'inspecting'), id, 1000, 1000))).toBe('')
})

it('requires the exact archive, offset and phase before sending the next chunk or announcing inspection', () => {
  for (const received of [0, 150, 249.5, 251, 1001, NaN]) {
    expect(() => acknowledgedUpload(receipt(received), id, 250, 1000)).toThrow(expect.objectContaining({ verificationRequired: true }))
  }
  expect(() => checkArchiveReply({ cpanelImport: { id: '', state: 'uploading' } }, '', 'uploading')).toThrow()
  expect(() => acknowledgedUpload(receipt(250), otherId, 250, 1000)).toThrow()
  expect(() => acknowledgedUpload(receipt(250, 'inspecting'), id, 250, 1000)).toThrow()
  expect(() => acknowledgedUpload(receipt(1000), id, 1000, 1000)).toThrow()
  expect(() => acknowledgedUpload(receipt(1001), id, 1001, 1000)).toThrow()
})

it('accepts a matching import or sync acknowledgement and treats mismatched responses as unconfirmed', () => {
  for (const state of ['importing', 'syncing'] as const) {
    const reply = { cpanelImport: { id, state } }
    expect(() => checkArchiveReply(reply, id, state)).not.toThrow()
    expect(() => checkArchiveReply(reply, otherId, state)).toThrow()
    expect(() => checkArchiveReply({ cpanelImport: { id, state: 'imported' } }, id, state))
      .toThrow(expect.objectContaining({ verificationRequired: true }))
  }
})

it('distinguishes queued and running work from a successful import in both languages', () => {
  for (const [state, en, ar] of [
    ['queued', 'Queued', 'في الطابور'],
    ['inspecting', 'Inspecting', 'جارٍ الفحص'],
    ['importing', 'Importing', 'جارٍ الاستيراد'],
    ['syncing', 'Syncing', 'جارٍ المزامنة'],
    ['imported', 'Imported', 'مستورد'],
  ] as const) {
    for (const locale of ['ar', 'en'] as const) {
      const badge = renderToStaticMarkup(<ArchiveState locale={locale} state={state} />)
      expect(badge).toContain(locale === 'ar' ? ar : en)
      expect(badge.includes('ds-badge--ok')).toBe(state === 'imported')
      expect(badge).not.toMatch(/%|<progress/)
    }
  }
})
