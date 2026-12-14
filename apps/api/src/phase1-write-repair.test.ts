import { chmod, mkdir, mkdtemp } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { describe, expect, it, vi } from 'vitest'
import { createTestDb } from '@xpanel/db'
import { createTestStateStore, setStateOwnershipDepsForTests } from '@xpanel/state'
import { classifyCliInvocation } from './cli-privilege.ts'
import { createApiApp } from './server.ts'
import { assertStateWritable } from './state-access.ts'
import { TEST_SERVER_SECRET } from './testing.ts'

describe('phase-1 write repair', () => {
  it('re-executes root state commands as the xpanel user and keeps ownership repair on root', () => {
    expect(classifyCliInvocation({ platform: 'linux', uid: 0, command: 'reindex', serviceUid: 50 })).toBe('drop-to-xpanel')
    expect(classifyCliInvocation({ platform: 'linux', uid: 0, command: 'init-root', serviceUid: 50 })).toBe('drop-to-xpanel')
    expect(classifyCliInvocation({ platform: 'linux', uid: 0, command: 'status', serviceUid: 50 })).toBe('drop-to-xpanel')
    expect(classifyCliInvocation({ platform: 'linux', uid: 0, command: 'recover-provisioning', serviceUid: 50 })).toBe('drop-to-xpanel')
    expect(classifyCliInvocation({ platform: 'linux', uid: 0, command: 'init-quotas', serviceUid: 50 })).toBe('drop-to-xpanel')
    expect(classifyCliInvocation({ platform: 'linux', uid: 50, command: 'reset-password', serviceUid: 50 })).toBe('run')
    expect(classifyCliInvocation({ platform: 'linux', uid: 1000, command: 'reindex', serviceUid: 50 })).toBe('refuse')
    expect(classifyCliInvocation({ platform: 'linux', uid: 0, command: 'repair-state-ownership', serviceUid: 50 })).toBe('repair-as-root')
    expect(classifyCliInvocation({ platform: 'linux', uid: 50, command: 'repair-state-ownership', serviceUid: 50 })).toBe('refuse')
    expect(classifyCliInvocation({ platform: 'linux', uid: 0, command: 'help', serviceUid: 50 })).toBe('help')
    expect(classifyCliInvocation({ platform: 'darwin', uid: 0, command: 'status', serviceUid: null })).toBe('run')
  })

  it.skipIf(process.platform === 'win32')('fails startup with a clear error when an existing state directory is not writable', async () => {
    const root = await mkdtemp(join(tmpdir(), 'xpanel-state-access-'))
    const plans = join(root, 'plans')
    await mkdir(plans, { recursive: true })
    await chmod(plans, 0o550)
    await expect(assertStateWritable(root)).rejects.toMatchObject({
      code: 'PRECONDITION_FAILED',
      detail: { reason: 'state_not_writable', path: plans },
    })
    await chmod(plans, 0o750)
  })

  it('logs unexpected read failures without disclosing secrets or making write-state claims', async () => {
    const database = await createTestDb()
    const state = await createTestStateStore()
    const secret = 'SENSITIVE_SQL_CONNECTION_STRING_SECRET_12345'
    const errors: unknown[][] = []
    const spy = vi.spyOn(console, 'error').mockImplementation((...args) => { errors.push(args) })
    try {
      // Keep this isolated logging fixture writable by the process executing it.
      const fixtureOwner = typeof process.getuid === 'function' && typeof process.getgid === 'function'
        ? { uid: process.getuid(), gid: process.getgid() } : null
      setStateOwnershipDepsForTests({ lookup: name => name === 'xpanel' ? fixtureOwner : null })
      await expect(state.store.getWriterLock().waitForUnlocked()).resolves.toBeUndefined()
      const querySpy = vi.fn(database.db.query.bind(database.db)).mockRejectedValueOnce(new Error(secret))
      const fakeDb = {
        ...database.db,
        query: querySpy as unknown as typeof database.db.query,
      }
      const app = createApiApp({
        serverSecret: TEST_SERVER_SECRET,
        db: fakeDb,
        store: state.store,
      })
      const response = await app.fetch(new Request('http://panel.local/api/accounts', {
        method: 'GET',
        headers: { cookie: 'xpanel_session=probe-read-failure' },
      }))
      expect(response.status).toBe(500)
      const body = await response.json() as { code: string; detail: string; details?: { stateChanged?: boolean } }
      expect(body).toMatchObject({ code: 'INTERNAL_ERROR', detail: 'Internal server error' })
      expect(body.details).toBeUndefined()
      expect(JSON.stringify(body)).not.toContain(secret)
      expect(errors.some(line => String(line[0]).includes('GET /api/accounts') && String(line[0]).includes(secret))).toBe(true)
    } finally {
      setStateOwnershipDepsForTests(null)
      spy.mockRestore()
      await state.close()
      await database.close()
    }
  })
})
