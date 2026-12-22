import { renderToStaticMarkup } from 'react-dom/server'
import { expect, it, vi } from 'vitest'
import { Wizard, type WizardStep } from '../components/Wizard.tsx'
import { I18nProvider } from '../lib/i18n.tsx'

vi.mock('../lib/auth-context.tsx', () => ({ useAuth: () => ({ surface: 'xwhm' }) }))

it('leaves the summary and its column out of a step that asks for none', () => {
  const draw = (step: Partial<WizardStep>) => renderToStaticMarkup(
    <I18nProvider>
      <Wizard steps={[{ id: 'choose', title: 'Choose', content: null, ...step }]} summaryItems={[{ label: 'Archive', value: 'one.tar.gz' }]} onSubmit={() => {}} />
    </I18nProvider>,
  )
  expect(draw({})).toMatch(/grid-cols-\[minmax\(0,1fr\)_20rem\].*one\.tar\.gz/s)
  expect(draw({ summary: false })).not.toMatch(/20rem|one\.tar\.gz/)
})
