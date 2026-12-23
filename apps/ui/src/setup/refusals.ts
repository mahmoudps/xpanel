import { loadNamespace } from '../lib/i18n.tsx'
import { SetupError } from './api.ts'

await loadNamespace('setup')

const REFUSALS = ['name', 'php', 'modsecurity', 'address', 'certificate', 'running', 'unmeasured', 'server', 'step']

/** The key of the sentence that says why the service refused. */
export function refusalKey(error: unknown): string {
  const code = error instanceof SetupError ? error.code : ''
  return `setup.refusals.${REFUSALS.includes(code) ? code : 'unread'}`
}
