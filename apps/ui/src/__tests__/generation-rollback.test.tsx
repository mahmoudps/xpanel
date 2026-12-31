import type { ComponentType } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, it, vi } from 'vitest'
import { ToastProvider } from '../components/Toast.tsx'
import { I18nProvider } from '../lib/i18n.tsx'
import { findRouteMatch } from '../surfaces/manifests.ts'
import type { WorkspacePageProps } from '../surfaces/xwhm/server/shared.tsx'
import UpgradePage from '../surfaces/xwhm/server/UpgradePage.tsx'
import { renderLoaded } from './live-loaders.ts'

// The page opens on its list of generations.
vi.mock('react', async (original) => {
  const react = await original<typeof import('react')>()
  return { ...react, useState: (initial: unknown) => react.useState(initial === 'releases' ? 'generations' : initial) }
})
vi.mock('../lib/live-resource.ts', async original =>
  (await import('./live-loaders.ts')).withRecordedLoaders(await original()))
vi.mock('../lib/auth-context.tsx', () => ({ useAuth: () => ({ surface: 'xwhm' }) }))

it('returns only to settings that were live and then replaced', async () => {
  const generations = ['active', 'superseded', 'failed', 'rolled_back'].map((status, at) => ({
    id: 9 - at, status, checksum: 'c'.repeat(64), actor: 'root', createdAt: '2026-12-20T10:00:00.000Z',
  }))
  const replies: Readonly<Record<string, object>> = {
    '/api/generations': { generations },
    '/api/server/update-preferences': { revision: 'p', tier: 'stable', updates: 'manual', majorDelayDays: 0 },
  }
  vi.spyOn(globalThis, 'fetch').mockImplementation(async input =>
    Response.json(replies[String(input)] ?? {}, { status: replies[String(input)] ? 200 : 404 }))
  const { section, page } = findRouteMatch('xwhm', '/whm/server/upgrade')!
  const Page = UpgradePage as ComponentType<WorkspacePageProps>
  const html = await renderLoaded(() => renderToStaticMarkup(
    <I18nProvider><ToastProvider><Page surface="xwhm" section={section} page={page} /></ToastProvider></I18nProvider>,
  ))
  const buttons = html.split('<button').filter(part => part.split('</button>')[0]!.endsWith('Rollback'))
  expect(buttons.map(button => !/^[^>]* disabled=""/.test(button))).toEqual([false, true, false, false])
})
