import { readFileSync } from 'node:fs'
import { describe, expect, it } from 'vitest'
import { currentRootOperatorBinding, parseRootOperatorRequest, rootOperatorAttentionLine } from './root-operator.mjs'
import { runRootOperatorEntry } from './root-operator-entry.mjs'

const request = () => ({ operationId: '12345678-1234-1234-1234-123456789abc', kind: 'upgrade', expectedArchiveSha256: 'a'.repeat(64) })
describe('distinct root operator request syntax; no peer or native acceptance claim', () => {
  it('accepts only a bounded command identity and never request authority', () => {
    expect(parseRootOperatorRequest(request())).toEqual(request())
    expect(Object.isFrozen(parseRootOperatorRequest({ ...request(), kind: 'recover' }))).toBe(true)
  })
  it.each(['actor', 'principalId', 'artifactPath', 'signingKeyPath', 'provider', 'ready', 'force', 'root'])('rejects supplied %s authority', key => {
    expect(() => parseRootOperatorRequest({ ...request(), [key]: true })).toThrow('ROOT_OPERATOR_REQUEST_INVALID')
  })
  it.each([null, {}, { ...request(), kind: 'uninstall' }, { ...request(), expectedArchiveSha256: Object('a'.repeat(64)) }, { ...request(), operationId: '../other' }])('rejects malformed identity', value => {
    expect(() => parseRootOperatorRequest(value)).toThrow('ROOT_OPERATOR_REQUEST_INVALID')
  })
  it('journals the failed step and a bounded one-line reason beside the stable code', () => {
    const details = { phase: 'retirement_pending', qualified: false, step: 'rewind:units', reason: 'generation 5 requires operator attention:\nline two' }
    expect(rootOperatorAttentionLine('upgrade', { code: 'LIFECYCLE_ROLLBACK_FAILED', details }))
      .toBe('xpanel-root-operator-attention kind=upgrade code=LIFECYCLE_ROLLBACK_FAILED step=rewind:units reason="generation 5 requires operator attention: line two"\n')
    expect(rootOperatorAttentionLine('upgrade', { code: 'LIFECYCLE_ROLLBACK_FAILED', details: { ...details, reason: 'x'.repeat(900) } }))
      .toBe(`xpanel-root-operator-attention kind=upgrade code=LIFECYCLE_ROLLBACK_FAILED step=rewind:units reason="${'x'.repeat(400)}"\n`)
    expect(rootOperatorAttentionLine('recover', { code: 'bad code', details: { step: 'Rewind units', reason: 'r' } })).toBe('xpanel-root-operator-attention kind=recover code=UNSTABLE\n')
  })
  it('does not invoke accessors or expose a binding outside the live native scope', async () => {
    const value = request(); let touched = false
    Object.defineProperty(value, 'kind', { enumerable: true, get() { touched = true; return 'upgrade' } })
    expect(() => parseRootOperatorRequest(value)).toThrow('ROOT_OPERATOR_REQUEST_INVALID')
    expect(touched).toBe(false)
    expect(await currentRootOperatorBinding()).toBeNull()
  })

  it('invokes release retention only after coordinator ownership closes on succeeded upgrade', async () => {
    const rootOperatorSource = readFileSync(new URL('./root-operator.mjs', import.meta.url), 'utf8')
    expect(rootOperatorSource).not.toContain('pruneReleasesAfterUpgrade')

    const events: string[] = []
    const deps = (phase: 'succeeded' | 'attention', pruneError?: Error) => ({
      withVerifiedCoordinatorOwnership: async <T>(cb: (ownership: unknown) => Promise<T>) => {
        events.push('ownership.enter')
        try { return await cb({}) } finally { events.push('ownership.exit') }
      },
      coordinatorOwnershipInfo: () => ({
        nodePath: '/usr/bin/node',
        helper: { releaseRoot: '/opt/xpanel/releases/0.1.76', archiveSha256: 'a'.repeat(64) },
      }),
      assertCoordinatorOwnershipCurrent: async () => { events.push('ownership.current') },
      dispatchPreparedRootOperation: async () => { events.push('dispatch'); return { operationId: request().operationId, phase, exitCode: phase === 'succeeded' ? 0 : 6, resultDigest: 'b'.repeat(64), retryAllowed: false as const } },
      pruneReleasesAfterUpgrade: async () => { events.push('prune'); if (pruneError) throw pruneError },
      realpath: async (path: string) => path,
      readlink: async () => '/usr/bin/node',
      entryPath: '/opt/xpanel/releases/0.1.76/scripts/root-operator-entry.mjs',
      argvPath: '/opt/xpanel/releases/0.1.76/scripts/root-operator-entry.mjs',
    })

    const succeeded = await runRootOperatorEntry(request(), deps('succeeded', new Error('non-fatal retention failure')))
    expect(succeeded.phase).toBe('succeeded')
    expect(events).toEqual(['ownership.enter', 'ownership.current', 'dispatch', 'ownership.exit', 'prune'])

    events.length = 0
    const attention = await runRootOperatorEntry(request(), deps('attention'))
    expect(attention.phase).toBe('attention')
    expect(events).toEqual(['ownership.enter', 'ownership.current', 'dispatch', 'ownership.exit'])

    events.length = 0
    const recover = await runRootOperatorEntry({ ...request(), kind: 'recover' }, deps('succeeded'))
    expect(recover.phase).toBe('succeeded')
    expect(events).toEqual(['ownership.enter', 'ownership.current', 'dispatch', 'ownership.exit'])
  })
})
