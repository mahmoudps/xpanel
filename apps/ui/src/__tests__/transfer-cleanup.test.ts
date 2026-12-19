import { expect, it } from 'vitest'
import { cleanupIndices } from '../surfaces/xwhm/server/TransferCleanup.tsx'

it('uses the reviewed defaults, preserves a cleared list and sends only unique known indices', () => {
  const rows = [
    { kind: 'file', target: '.cagefs', selected: true },
    { kind: 'htaccess-block', target: 'public_html/.htaccess', selected: true },
    { kind: 'dns-record', target: 'webmail.example.test A', selected: false },
  ] as const
  expect(cleanupIndices(rows)).toEqual([0, 1])
  expect(cleanupIndices(rows, [])).toEqual([])
  expect(cleanupIndices(rows, [2, 1, 2, 3])).toEqual([1, 2])
})
