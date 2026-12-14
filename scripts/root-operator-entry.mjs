import { realpath, readlink } from 'node:fs/promises'
import { fileURLToPath } from 'node:url'
import { requireLinuxRoot } from './lifecycle-ownership.mjs'
import { withVerifiedCoordinatorOwnership, coordinatorOwnershipInfo, assertCoordinatorOwnershipCurrent } from './coordinator-ownership.mjs'
import { dispatchPreparedRootOperation, rootOperatorReviewRecord } from '../apps/agent/src/ops-upgrade-operator.ts'

// Root OS operator entry from the authenticated helper. No request-controlled authority or source paths.
export async function runRootOperatorEntry(
  input,
  deps = {
    withVerifiedCoordinatorOwnership,
    coordinatorOwnershipInfo,
    assertCoordinatorOwnershipCurrent,
    dispatchPreparedRootOperation,
    pruneReleasesAfterUpgrade: async () => (await import('./release-retention.mjs')).pruneReleasesAfterUpgrade(),
    realpath,
    readlink,
    entryPath: fileURLToPath(import.meta.url),
    argvPath: process.argv[1],
  },
) {
  const result = await deps.withVerifiedCoordinatorOwnership(async ownership => {
    const info = deps.coordinatorOwnershipInfo(ownership), source = info.helper.releaseRoot + '/scripts/root-operator-entry.mjs'
    if (input.expectedArchiveSha256 !== info.helper.archiveSha256 || await deps.realpath(deps.entryPath) !== source
      || await deps.realpath(deps.argvPath) !== source || await deps.readlink('/proc/self/exe') !== await deps.realpath(info.nodePath)) throw new Error('ROOT_OPERATOR_ENTRY_UNOWNED')
    await deps.assertCoordinatorOwnershipCurrent(ownership)
    return deps.dispatchPreparedRootOperation(input, ownership)
  })
  // Release retention unlinks retired hardlinked releases; run it only after coordinator ownership pins close.
  if (input.kind === 'upgrade' && result.phase === 'succeeded') {
    try { await deps.pruneReleasesAfterUpgrade() } catch { /* non-fatal post-settlement retention */ }
  }
  return result
}

if (import.meta.main) {
  requireLinuxRoot()
  const args = process.argv.slice(2)
  if (args.length !== 3 || !/^--kind=(upgrade|recover)$/.test(args[0]) || !/^--archive-sha256=[0-9a-f]{64}$/.test(args[1])
    || !/^--operation-id=[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/.test(args[2])
    || process.version !== 'v26.12.1' || process.env.NODE_OPTIONS || process.env.NODE_PATH) throw new Error('ROOT_OPERATOR_ENTRY_INVALID')
  const input = { kind: args[0].slice(7), expectedArchiveSha256: args[1].slice(17), operationId: args[2].slice(15) }
  try {
    const result = await runRootOperatorEntry(input)
    process.stdout.write(JSON.stringify(result) + '\n')
    process.exitCode = result.phase === 'succeeded' ? 0 : 1
  } catch (error) {
    process.stderr.write(JSON.stringify(rootOperatorReviewRecord(input.operationId, error)) + '\n')
    process.exitCode = 1
  }
}
