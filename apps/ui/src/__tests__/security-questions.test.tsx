import type { ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryRouter } from 'react-router'
import { describe, expect, it, vi } from 'vitest'
import { ToastProvider } from '../components/Toast.tsx'
import { ApiError } from '../lib/api-client.ts'
import { I18nProvider } from '../lib/i18n.tsx'
import { SecurityQuestionsChallenge } from '../surfaces/login/SecurityQuestionsChallenge.tsx'
import { ExternalIdentitiesPanel, questionRows, SecurityQuestionsPanel } from '../surfaces/SignInSecurity.tsx'

const questions = [
  { position: 1, question: 'First pet name?' },
  { position: 2, question: 'City of birth?' },
]
const limits = { minQuestions: 2, maxQuestions: 5, maxAddresses: 64 }

vi.mock('../lib/auth-context.tsx', () => ({ useAuth: () => ({ surface: 'xpanel', theme: 'light', context: { branding: {}, supportEmail: null } }) }))
vi.mock('../lib/live-resource.ts', async original => ({
  ...await original<typeof import('../lib/live-resource.ts')>(),
  useLiveResource: () => ({
    loading: false,
    stale: false,
    error: null,
    reload: vi.fn(),
    data: {
      policy: { verifiedIpSignIn: true },
      questions,
      limits,
      addresses: [{ address: '198.51.100.7', source: 'answered', createdAt: '2026-12-20T08:00:00.000Z' }],
      client: { address: '198.51.100.8', verified: false },
      identities: [{ id: 'i1', providerId: 'example', issuer: 'https://id.example', subject: 's', label: 'alice@id.example', createdAt: '2026-12-20T08:00:00.000Z', lastUsedAt: null }],
      providers: [{ id: 'example', label: 'Example' }],
    },
  }),
}))

const render = (node: ReactNode) =>
  renderToStaticMarkup(<MemoryRouter><I18nProvider><ToastProvider>{node}</ToastProvider></I18nProvider></MemoryRouter>)

describe('security questions', () => {
  it('reads the questions a refused sign-in asks', () => {
    const asked = new ApiError(401, 'refused', { securityQuestionsRequired: true, questions })
    expect(asked.securityQuestions).toEqual(questions)
    expect(new ApiError(401, 'refused').securityQuestions).toBeNull()
  })

  it('asks every question with a hidden answer at sign-in', () => {
    const html = render(
      <SecurityQuestionsChallenge username="alice" password="x" questions={questions} onCancel={vi.fn()} onSuccess={vi.fn()} />,
    )
    expect(html).toContain('First pet name?')
    expect(html).toContain('City of birth?')
    expect(html.match(/<input[^>]*type="password"/g)).toHaveLength(2)

    const externalHtml = render(
      <SecurityQuestionsChallenge username="" password="" externalSignIn questions={questions} onCancel={vi.fn()} onSuccess={vi.fn()} />,
    )
    expect(externalHtml).toContain('First pet name?')
    expect(externalHtml.match(/<input[^>]*type="password"/g)).toHaveLength(2)
  })

  it('offers the fewest questions a set can hold and never invents an answer', () => {
    expect(questionRows({ questions: [], limits })).toHaveLength(2)
    expect(questionRows({ questions, limits })).toEqual(questions.map(({ question }) => ({ question, answer: '' })))
  })

  it('shows the saved questions, the verified addresses and this device', () => {
    const html = render(<SecurityQuestionsPanel totpEnabled={false} />)
    expect(html).toContain('value="First pet name?"')
    expect(html).toContain('198.51.100.7')
    expect(html).toContain('Add this device')
  })
})

describe('linked identities', () => {
  it('lists what is linked and offers each provider', () => {
    const html = render(<ExternalIdentitiesPanel />)
    expect(html).toContain('alice@id.example')
    expect(html).toContain('Never used')
    expect(html).toContain('Link Example')
  })
})
