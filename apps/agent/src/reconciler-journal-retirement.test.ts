import { afterEach, describe, expect, it } from 'vitest'
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { ReconcilerJournal } from './reconciler-journal.ts'

const tempDirs: string[] = []

afterEach(async () => {
  await Promise.all(tempDirs.splice(0).map(dir => rm(dir, { recursive: true, force: true })))
})

describe('ReconcilerJournal.readRetirements fail-closed validation', () => {
  const account = { id: 'acct-1', username: 'alice', uid: 20001 }

  it('returns empty map when retirement file is absent and reads valid records', async () => {
    const dir = await mkdtemp(join(tmpdir(), 'xp-ret-test-'))
    tempDirs.push(dir)
    const journal = new ReconcilerJournal(dir)
    expect((await journal.readRetirements([account])).size).toBe(0)

    await journal.saveRetirement({
      schemaVersion: 1,
      accountId: account.id,
      username: account.username,
      uid: account.uid,
      user: 'removed',
    })
    expect((await journal.readRetirements([account])).get(account.id)).toBe('removed')
  })

  it.each(['null', 'false', '0', '""', '{corrupt', '[]', '123'])(
    'fails closed on corrupted retirement JSON payload %s',
    async (payload) => {
      const dir = await mkdtemp(join(tmpdir(), 'xp-ret-test-'))
      tempDirs.push(dir)
      const journal = new ReconcilerJournal(dir)
      await mkdir(join(dir, 'generations', 'journal'), { recursive: true, mode: 0o750 })
      await writeFile(join(dir, 'generations', 'journal', 'retirement-acct-1.json'), payload, 'utf8')

      await expect(journal.readRetirements([account])).rejects.toMatchObject({
        code: 'PRECONDITION_FAILED',
        detail: { stateChanged: false, verificationRequired: true },
      })
    },
  )

  it('fails closed on identity-mismatched retirement record', async () => {
    const dir = await mkdtemp(join(tmpdir(), 'xp-ret-test-'))
    tempDirs.push(dir)
    const journal = new ReconcilerJournal(dir)
    await mkdir(join(dir, 'generations', 'journal'), { recursive: true, mode: 0o750 })
    await writeFile(
      join(dir, 'generations', 'journal', 'retirement-acct-1.json'),
      JSON.stringify({
        schemaVersion: 1,
        accountId: account.id,
        username: 'bob',
        uid: account.uid,
        user: 'removed',
      }),
      'utf8',
    )

    await expect(journal.readRetirements([account])).rejects.toMatchObject({
      code: 'PRECONDITION_FAILED',
      detail: { stateChanged: false, verificationRequired: true },
    })
  })
})
