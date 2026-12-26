import {
  ArrowUp,
  Folder,
  GitBranch,
  GitCommitHorizontal,
  KeyRound,
  Plus,
  RefreshCw,
  Rocket,
  RotateCcw,
  Search,
  Trash2,
  Webhook,
} from 'lucide-react'
import { useCallback, useMemo, useRef, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { Columns } from '../../../components/Columns.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { ScrollRegion } from '../../../components/ScrollRegion.tsx'
import { Select } from '../../../components/Select.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { ApiError, apiDelete, apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatBytes, formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { isLimitedMember } from '../../../lib/member-role.ts'
import {
  CopyValueButton,
  FactRow,
  FilesLoadError,
  FilesTableLoading,
  formatApiError,
  useFilePageMeta,
  type WorkspacePageProps,
} from './shared.tsx'
import { FolderPathField } from './FolderPathField.tsx'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

interface GitBranchInfo {
  readonly name: string
  readonly hash: string
  readonly current: boolean
}

interface GitCommitInfo {
  readonly hash: string
  readonly at: string
  readonly subject: string
}

interface GitRepositoryView {
  readonly path: string
  readonly branch: string
  readonly head: string | null
  readonly dirty: boolean
  readonly changedFiles: number
  readonly branches: readonly GitBranchInfo[]
  readonly commits: readonly GitCommitInfo[]
  readonly remote: string | null
}

interface GitDeployment {
  readonly commit: string
  readonly at: string
  readonly op?: 'deploy' | 'rollback'
}

interface GitWebhookView {
  readonly configured: boolean
  readonly url: string | null
  readonly updatedAt: string | null
}

interface AccountGitView {
  readonly revision: string
  readonly repositories: readonly string[]
  readonly selected: GitRepositoryView | null
  readonly deployed: GitDeployment | null
  readonly releases?: readonly GitDeployment[]
  readonly webhook?: GitWebhookView | null
  readonly nativeAvailable: boolean
}

interface SshKeyEntry {
  readonly line: number
  readonly type: string
  readonly fingerprint: string
  readonly comment: string
  readonly bits: number | null
  readonly allowed: boolean
}

interface AccountSshView {
  readonly file: { readonly revision: string }
  readonly keys: readonly SshKeyEntry[]
  readonly capacity: { readonly maxKeys: number; readonly used: number }
  readonly capabilities: { readonly canAdd: boolean; readonly canRemove: boolean }
}

type GitTreeResult = {
  readonly view: 'tree'
  readonly rev: string
  readonly dir: string
  readonly entries: readonly { readonly name: string; readonly kind: 'blob' | 'tree' | 'commit'; readonly mode: string; readonly sizeBytes: number | null }[]
}

type GitBlobResult = {
  readonly view: 'blob'
  readonly rev: string
  readonly file: string
  readonly sizeBytes: number
  readonly state: 'text' | 'binary' | 'too-large'
  readonly text: string | null
}

type GitGrepResult = {
  readonly view: 'grep'
  readonly rev: string
  readonly matches: readonly { readonly file: string; readonly line: number; readonly text: string }[]
}

const GIT_PATH_RE = /^[A-Za-z0-9_][A-Za-z0-9._-]*(?:\/[A-Za-z0-9_][A-Za-z0-9._-]*)*$/
const GIT_BRANCH_RE = /^[A-Za-z0-9][A-Za-z0-9._/-]*$/

function isValidGitHttpsUrl(value: string): boolean {
  if (!/^https:\/\/[A-Za-z0-9.-]+\/[A-Za-z0-9_./-]+$/.test(value)) return false
  try {
    const parsed = new URL(value)
    return parsed.protocol === 'https:' && !parsed.username && !parsed.password && !parsed.port && !parsed.search && !parsed.hash
  } catch {
    return false
  }
}

export function GitDeploymentsPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, capabilityState, breadcrumbs } = useFilePageMeta(props)
  const { pushToast } = useToast()
  const { me, principal } = useAuth()
  const keysClosed = isLimitedMember(principal)
  const canBrowseFiles = !me?.disabledFeatures?.includes('gitweb')

  // The repository the user inspected; a ref so a reload right after choosing reads it.
  const selectedPathRef = useRef('')
  // The last inspect failure, read by inspectRepository after its reload.
  const inspectErrorRef = useRef<unknown>(null)
  const { data, loading, error: rawLoadError, reload: loadGitList } = useLiveResource(async (signal) => {
    const [res, sshRes] = await Promise.all([
      apiGet<AccountGitView>('/api/account/git', { signal }),
      keysClosed ? { view: null, error: null } : apiGet<AccountSshView>('/api/account/ssh/keys', { silentAuth: true, signal })
        .then(view => ({ view, error: null }), (error: unknown) => ({ view: null, error })),
    ])
    const wanted = selectedPathRef.current
    const path = wanted && res.repositories.includes(wanted)
      ? wanted
      : res.selected ? '' : (res.repositories[0] ?? '')
    let view = res
    inspectErrorRef.current = null
    if (path && res.selected?.path !== path) {
      try {
        view = await apiPost<AccountGitView>('/api/account/git', { op: 'inspect', path })
      } catch (err) {
        inspectErrorRef.current = err
      }
    }
    return { gitView: view, sshView: sshRes.view, sshReadError: sshRes.error }
  }, { topics: ['state', 'job'], deps: [keysClosed] })
  const gitView = data?.gitView ?? null
  const sshView = data?.sshView ?? null
  // A plan without SSH access refuses the read (403); any other failure is a failed read.
  const sshReadProblem = data?.sshReadError && !(data.sshReadError instanceof ApiError && data.sshReadError.status === 403)
    ? formatApiError(data.sshReadError, locale)
    : null
  const loadError = useMemo(
    () => (rawLoadError ? formatApiError(rawLoadError, locale) : null),
    [rawLoadError, locale],
  )
  const [actionBusy, setActionBusy] = useState(false)

  // Branch & Rollback selectors: the user's pick, else the inspected repository's current values
  const [branchPick, setBranchChoice] = useState<string | null>(null)
  const [rollbackPick, setRollbackCommit] = useState<string | null>(null)
  const branchChoice = branchPick ?? gitView?.selected?.branch ?? ''
  const rollbackCommit = rollbackPick ?? gitView?.releases?.[0]?.commit ?? ''
  const [rotatedWebhookUrl, setRotatedWebhookUrl] = useState<string | null>(null)

  // Create / Clone Dialog
  const [createOpen, setCreateOpen] = useState(false)
  const [createMode, setCreateMode] = useState<'clone' | 'init'>('clone')
  const [repoPath, setRepoPath] = useState('')
  const [repoUrl, setRepoUrl] = useState('')
  const [initialBranch, setInitialBranch] = useState('main')
  const [createBusy, setCreateBusy] = useState(false)
  const [createError, setCreateError] = useState<string | null>(null)
  // The repository list revision when the dialog opened; a concurrent change then gets a 409.
  const [createRevision, setCreateRevision] = useState('')
  const openCreateDialog = () => {
    setCreateRevision(gitView?.revision ?? '')
    setCreateOpen(true)
  }

  // Confirm Dialogs
  const [confirmOp, setConfirmOp] = useState<
    | { readonly op: 'remove'; readonly path: string }
    | { readonly op: 'rollback'; readonly path: string; readonly targetCommit: string }
    | { readonly op: 'webhook-rotate'; readonly path: string }
    | null
  >(null)

  // SSH Deploy Keys
  const [newSshKey, setNewSshKey] = useState('')
  const [sshBusy, setSshBusy] = useState(false)
  const [sshError, setSshError] = useState<string | null>(null)
  const [keyQuery, setKeyQuery] = useState('')
  const [deleteKeyFp, setDeleteKeyFp] = useState<string | null>(null)

  // Git Tree & Search Viewer
  const [viewerTab, setViewerTab] = useState('commits')
  const [treeResult, setTreeResult] = useState<GitTreeResult | null>(null)
  const [blobResult, setBlobResult] = useState<GitBlobResult | null>(null)
  const [grepQuery, setGrepQuery] = useState('')
  const [grepResult, setGrepResult] = useState<GitGrepResult | null>(null)
  const [viewerBusy, setViewerBusy] = useState(false)

  const syncSelectedFromView = useCallback(async (next: AccountGitView) => {
    if (next.selected) selectedPathRef.current = next.selected.path
    setBranchChoice(null)
    setRollbackCommit(null)
    await loadGitList()
  }, [loadGitList])

  const inspectRepository = useCallback(async (path: string) => {
    if (actionBusy) return
    setActionBusy(true)
    setRotatedWebhookUrl(null)
    setTreeResult(null)
    setBlobResult(null)
    setGrepResult(null)
    const previousPath = selectedPathRef.current
    selectedPathRef.current = path
    inspectErrorRef.current = null
    setBranchChoice(null)
    setRollbackCommit(null)
    await loadGitList()
    const failure = inspectErrorRef.current
    if (failure) {
      pushToast({
        title: translate(locale, 'xpanelFiles.gitDeployments.couldNotInspectRepository'),
        description: formatApiError(failure, locale).message,
        tone: 'bad',
      })
      // Return to the repository that was shown before.
      selectedPathRef.current = previousPath
      await loadGitList()
    }
    setActionBusy(false)
  }, [actionBusy, loadGitList, pushToast, locale])

  const handleCreateOrClone = async () => {
    if (!gitView || createBusy) return
    setCreateError(null)
    const cleanPath = repoPath.trim()
    if (!GIT_PATH_RE.test(cleanPath)) {
      setCreateError(translate(locale, 'xpanelFiles.gitDeployments.enterValidRepositoryPathRelative'))
      return
    }
    if (createMode === 'clone' && !isValidGitHttpsUrl(repoUrl.trim())) {
      setCreateError(translate(locale, 'xpanelFiles.gitDeployments.enterValidPublicHttpsRepository'))
      return
    }
    if (createMode === 'init' && !GIT_BRANCH_RE.test(initialBranch.trim())) {
      setCreateError(translate(locale, 'xpanelFiles.gitDeployments.enterValidBranchNameExample'))
      return
    }

    setCreateBusy(true)
    try {
      const body = createMode === 'clone'
        ? { op: 'clone', path: cleanPath, url: repoUrl.trim(), expectedRevision: createRevision }
        : { op: 'init', path: cleanPath, branch: initialBranch.trim(), expectedRevision: createRevision }
      const res = await apiPost<AccountGitView>('/api/account/git', body)
      await syncSelectedFromView(res)
      setCreateOpen(false)
      setRepoPath('')
      setRepoUrl('')
      pushToast({
        title: createMode === 'clone'
          ? translate(locale, 'xpanelFiles.gitDeployments.repositoryCloned')
          : translate(locale, 'xpanelFiles.gitDeployments.repositoryInitialized'),
        description: cleanPath,
        tone: 'ok',
      })
    } catch (err) {
      setCreateError(formatApiError(err, locale).message)
    } finally {
      setCreateBusy(false)
    }
  }

  const handleQuickGitAction = async (op: 'checkout' | 'pull') => {
    if (!gitView || !gitView.selected || !gitView.selected.head || actionBusy) return
    setActionBusy(true)
    try {
      const payload = op === 'checkout'
        ? {
            op: 'checkout',
            path: gitView.selected.path,
            branch: branchChoice,
            expectedHead: gitView.selected.head,
            expectedRevision: gitView.revision,
          }
        : {
            op: 'pull',
            path: gitView.selected.path,
            expectedHead: gitView.selected.head,
            expectedRevision: gitView.revision,
          }
      const res = await apiPost<AccountGitView>('/api/account/git', payload)
      await syncSelectedFromView(res)
      pushToast({
        title: op === 'checkout'
          ? translate(locale, 'xpanelFiles.gitDeployments.branchSwitched')
          : translate(locale, 'xpanelFiles.gitDeployments.pulledLatestChanges'),
        tone: 'ok',
      })
    } catch (err) {
      pushToast({
        title: translate(locale, 'xpanelFiles.gitDeployments.gitOperationFailed'),
        description: formatApiError(err, locale).message,
        tone: 'bad',
      })
    } finally {
      setActionBusy(false)
    }
  }

  const runGitOp = async (request: NonNullable<typeof confirmOp> | { readonly op: 'deploy'; readonly path: string }) => {
    if (!gitView) return
    const payload = request.op === 'rollback'
      ? {
          op: 'rollback',
          path: request.path,
          targetCommit: request.targetCommit,
          expectedRevision: gitView.revision,
        }
      : {
          op: request.op,
          path: request.path,
          expectedRevision: gitView.revision,
        }
    const res = await apiPost<AccountGitView>('/api/account/git', payload)
    await syncSelectedFromView(res)
    if (request.op === 'webhook-rotate' && res.webhook?.url) {
      const absUrl = new URL(res.webhook.url, window.location.origin).href
      setRotatedWebhookUrl(absUrl)
    }
    pushToast({
      title: request.op === 'deploy'
        ? translate(locale, 'xpanelFiles.gitDeployments.deploymentSucceeded')
        : request.op === 'rollback'
          ? translate(locale, 'xpanelFiles.gitDeployments.rollbackSucceeded')
          : request.op === 'webhook-rotate'
            ? translate(locale, 'xpanelFiles.gitDeployments.webhookUrlRotated')
            : translate(locale, 'xpanelFiles.gitDeployments.repositoryRemovedList'),
      tone: 'ok',
    })
  }

  const handleDeploy = async (path: string) => {
    if (actionBusy) return
    setActionBusy(true)
    try {
      await runGitOp({ op: 'deploy', path })
    } catch (err) {
      pushToast({ title: translate(locale, 'xpanelFiles.gitDeployments.deploymentFailed'), description: formatApiError(err, locale).message, tone: 'bad' })
    } finally {
      setActionBusy(false)
    }
  }

  const loadGitTree = async (dir = '') => {
    if (!gitView?.selected || viewerBusy) return
    setViewerBusy(true)
    try {
      const params = new URLSearchParams({
        view: 'tree',
        path: gitView.selected.path,
        rev: gitView.selected.branch || 'HEAD',
        ...(dir ? { dir } : {}),
      })
      const res = await apiGet<GitTreeResult>(`/api/account/git/view?${params.toString()}`)
      setTreeResult(res)
      setBlobResult(null)
    } catch (err) {
      pushToast({ title: translate(locale, 'xpanelFiles.gitDeployments.couldNotLoadRepositoryFiles'), description: formatApiError(err, locale).message, tone: 'bad' })
    } finally {
      setViewerBusy(false)
    }
  }

  const loadGitBlob = async (file: string) => {
    if (!gitView?.selected || viewerBusy) return
    setViewerBusy(true)
    try {
      const params = new URLSearchParams({
        view: 'blob',
        path: gitView.selected.path,
        rev: gitView.selected.branch || 'HEAD',
        file,
      })
      const res = await apiGet<GitBlobResult>(`/api/account/git/view?${params.toString()}`)
      setBlobResult(res)
    } finally {
      setViewerBusy(false)
    }
  }

  const runGitSearch = async () => {
    if (!gitView?.selected || !grepQuery.trim() || viewerBusy) return
    setViewerBusy(true)
    try {
      const params = new URLSearchParams({
        view: 'grep',
        path: gitView.selected.path,
        rev: gitView.selected.branch || 'HEAD',
        text: grepQuery.trim(),
      })
      const res = await apiGet<GitGrepResult>(`/api/account/git/view?${params.toString()}`)
      setGrepResult(res)
    } catch (err) {
      pushToast({ title: translate(locale, 'xpanelFiles.gitDeployments.searchFailed'), description: formatApiError(err, locale).message, tone: 'bad' })
    } finally {
      setViewerBusy(false)
    }
  }

  const handleAddSshKey = async () => {
    if (!sshView || !newSshKey.trim() || sshBusy) return
    setSshBusy(true)
    setSshError(null)
    try {
      await apiPost<AccountSshView>('/api/account/ssh/keys', {
        expectedRevision: sshView.file.revision,
        key: newSshKey.trim(),
      })
      await loadGitList()
      setNewSshKey('')
      pushToast({ title: translate(locale, 'xpanelFiles.gitDeployments.sshDeployKeyAdded'), tone: 'ok' })
    } catch (err) {
      setSshError(formatApiError(err, locale).message)
    } finally {
      setSshBusy(false)
    }
  }

  const handleRemoveSshKey = async () => {
    if (!sshView || !deleteKeyFp) return
    await apiDelete<AccountSshView>('/api/account/ssh/keys', {
      expectedRevision: sshView.file.revision,
      fingerprint: deleteKeyFp,
    })
    await loadGitList()
    pushToast({ title: translate(locale, 'xpanelFiles.gitDeployments.sshKeyRemoved'), tone: 'ok' })
  }

  const repoRows = useMemo(
    () => (gitView?.repositories ?? []).map(path => ({ path })),
    [gitView],
  )

  const repoColumns = useMemo<DataTableColumn<{ readonly path: string }>[]>(() => [
    {
      id: 'path',
      header: translate(locale, 'xpanelFiles.gitDeployments.repositoryPath'),
      sortValue: row => row.path,
      mobileRole: 'primary',
      cell: row => {
        const isSelected = gitView?.selected?.path === row.path
        return (
          <div className="flex items-center gap-2">
            <GitBranch className="size-4 text-accent shrink-0" aria-hidden="true" />
            <button
              type="button"
              onClick={() => {
                void inspectRepository(row.path)
              }}
              className={`font-mono text-[13px] text-start cursor-pointer min-h-[44px] sm:min-h-0 flex items-center ${
                isSelected ? 'font-bold text-accent underline' : 'font-semibold text-text hover:text-accent'
              }`}
            >
              <Bdi>{row.path}</Bdi>
            </button>
          </div>
        )
      },
    },
    {
      id: 'status',
      header: t('common.status'),
      mobileRole: 'metric',
      cell: row => {
        const isSelected = gitView?.selected?.path === row.path
        if (!isSelected || !gitView?.selected) {
          return <StatusBadge tone="neutral" label={translate(locale, 'xpanelFiles.gitDeployments.registered')} />
        }
        return (
          <StatusBadge
            tone={gitView.selected.dirty ? 'warn' : 'ok'}
            label={
              gitView.selected.dirty
                ? translate(locale, 'xpanelFiles.gitDeployments.changedfilesModified', { changedFiles: formatNumber(gitView.selected.changedFiles, locale) })
                : gitView.selected.branch
            }
          />
        )
      },
    },
  ], [locale, t, gitView, inspectRepository])

  const repoActions = useMemo<readonly RowAction<{ readonly path: string }>[]>(() => [
    {
      id: 'inspect',
      action: row => (
        <Button
          variant={gitView?.selected?.path === row.path ? 'primary' : 'secondary'}
          size="sm"
          loading={actionBusy && gitView?.selected?.path === row.path}
          onClick={() => {
            void inspectRepository(row.path)
          }}
        >
          {translate(locale, 'xpanelFiles.gitDeployments.inspect')}
        </Button>
      ),
    },
    {
      id: 'remove',
      action: row => (
        <Button
          variant="ghost"
          size="sm"
          className="text-bad hover:bg-bad-soft"
          aria-label={translate(locale, 'xpanelFiles.gitDeployments.removePath', { path: row.path })}
          onClick={() => setConfirmOp({ op: 'remove', path: row.path })}
        >
          <Trash2 className="size-3.5" />
        </Button>
      ),
    },
  ], [locale, gitView, actionBusy, inspectRepository])

  const selectedRepo = gitView?.selected ?? null
  const keyWords = keyQuery.trim().toLowerCase()
  const shownKeys = (sshView?.keys ?? []).filter(k => `${k.comment} ${k.type} ${k.fingerprint}`.toLowerCase().includes(keyWords))

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          <div className="inline-flex flex-wrap items-center gap-2">
            <LiveReadState state={capabilityState} />
            {gitView && !gitView.nativeAvailable && (
              <StatusBadge tone="warn" label={translate(locale, 'xpanelFiles.gitDeployments.gitRunnerUnavailable')} />
            )}
          </div>
        }
        primaryAction={{
          label: translate(locale, 'xpanelFiles.gitDeployments.createRepository'),
          icon: <Plus className="size-4" />,
          disabled: !gitView?.nativeAvailable,
          onClick: () => {
            setCreateError(null)
            openCreateDialog()
          },
        }}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              void loadGitList()
            },
          },
        ]}
      />

      {loading ? (
        <FilesTableLoading rows={4} columns={3} />
      ) : loadError ? (
        <FilesLoadError error={loadError} onRetry={loadGitList} />
      ) : (
        <>
          <DataTable
            rows={repoRows}
            columns={repoColumns}
            rowActions={repoActions}
            getRowId={row => row.path}
            getRowLabel={row => row.path}
            searchable
            searchPlaceholder={translate(locale, 'xpanelFiles.gitDeployments.searchRepositories')}
            searchMatcher={(row, q) => row.path.toLowerCase().includes(q)}
            pageSize={25}
            emptyTitle={translate(locale, 'xpanelFiles.gitDeployments.noGitRepositoriesRegistered')}
            emptyDescription={translate(locale, 'xpanelFiles.gitDeployments.clonePublicHttpsRepositoryInitialize')}
            emptyAction={
              <Button
                variant="primary"
                size="sm"
                disabled={!gitView?.nativeAvailable}
                onClick={() => {
                  setCreateError(null)
                  openCreateDialog()
                }}
              >
                {translate(locale, 'xpanelFiles.gitDeployments.createRepository')}
              </Button>
            }
          />

          {selectedRepo && (
            <div className="space-y-6">
              <Columns peers>
                {/* Repository Branch, Pull & Remote Controls */}
                <Card>
                  <CardHeader
                    title={<Bdi className="font-mono">{selectedRepo.path}</Bdi>}
                    subtitle={translate(locale, 'xpanelFiles.gitDeployments.branchSwitchingFastforwardPullsRequire')}
                    actions={
                      <StatusBadge
                        tone={selectedRepo.dirty ? 'warn' : 'ok'}
                        label={selectedRepo.dirty ? translate(locale, 'xpanelFiles.gitDeployments.dirtyTree') : translate(locale, 'xpanelFiles.gitDeployments.clean')}
                      />
                    }
                  />
                  <CardBody className="space-y-4">
                    <FactRow
                      label={translate(locale, 'xpanelFiles.gitDeployments.currentBranchHead')}
                      value={
                        <span className="inline-flex flex-wrap items-center gap-2">
                          <Bdi className="font-mono font-semibold">{selectedRepo.branch}</Bdi>
                          {selectedRepo.head && (
                            <Bdi className="font-mono text-[12px] text-muted">{selectedRepo.head.slice(0, 12)}</Bdi>
                          )}
                        </span>
                      }
                    />
                    <FactRow
                      label={translate(locale, 'xpanelFiles.gitDeployments.originRemote')}
                      value={selectedRepo.remote ? <Bdi className="font-mono text-[12px]">{selectedRepo.remote}</Bdi> : '—'}
                    />

                    <div className="flex flex-wrap items-end gap-3 pt-2">
                      <div className="flex-1 min-w-[180px]">
                        <Field label={translate(locale, 'xpanelFiles.gitDeployments.switchBranch')}>
                          {({ id }) => (
                            <Select
                              id={id}
                              value={branchChoice}
                              onValueChange={setBranchChoice}
                              disabled={selectedRepo.branches.length === 0 || actionBusy}
                              options={selectedRepo.branches.map(b => ({ value: b.name, label: b.name }))}
                            />
                          )}
                        </Field>
                      </div>
                      <Button
                        variant="secondary"
                        disabled={actionBusy || selectedRepo.dirty || !selectedRepo.head || !branchChoice || branchChoice === selectedRepo.branch}
                        onClick={() => {
                          void handleQuickGitAction('checkout')
                        }}
                      >
                        {translate(locale, 'xpanelFiles.gitDeployments.checkout')}
                      </Button>
                      <Button
                        variant="primary"
                        disabled={actionBusy || selectedRepo.dirty || !selectedRepo.head || !selectedRepo.remote}
                        onClick={() => {
                          void handleQuickGitAction('pull')
                        }}
                      >
                        {translate(locale, 'xpanelFiles.gitDeployments.pullFfonly')}
                      </Button>
                    </div>
                  </CardBody>
                </Card>

                {/* Deploy & Webhook Controls */}
                <Card>
                  <CardHeader
                    title={translate(locale, 'xpanelFiles.gitDeployments.deploymentWebhook')}
                    subtitle={translate(locale, 'xpanelFiles.gitDeployments.executesDeploymentTasksCpanelYml')}
                  />
                  <CardBody className="space-y-4">
                    <FactRow
                      label={translate(locale, 'xpanelFiles.gitDeployments.lastDeployedRelease')}
                      value={
                        gitView?.deployed ? (
                          <span className="inline-flex flex-wrap items-center gap-2">
                            <Bdi className="font-mono text-[13px]">{gitView.deployed.commit.slice(0, 12)}</Bdi>
                            <Bdi className="text-[12px] text-muted" data-ds-ts="true">
                              {formatDateTime(gitView.deployed.at, locale)}
                            </Bdi>
                          </span>
                        ) : (
                          translate(locale, 'xpanelFiles.gitDeployments.notDeployedYet')
                        )
                      }
                    />

                    <FactRow
                      label={translate(locale, 'xpanelFiles.gitDeployments.deployWebhookUrl')}
                      value={
                        rotatedWebhookUrl ? (
                          <div className="space-y-1">
                            <Bdi className="font-mono text-[12px] text-ok break-all block">{rotatedWebhookUrl}</Bdi>
                            <span className="text-[12px] text-muted block">
                              {translate(locale, 'xpanelFiles.gitDeployments.copySecretWebhookUrlNow')}
                            </span>
                          </div>
                        ) : gitView?.webhook?.url ? (
                          <Bdi className="font-mono text-[12px]">
                            {new URL(gitView.webhook.url, window.location.origin).href}
                          </Bdi>
                        ) : (
                          translate(locale, 'xpanelFiles.gitDeployments.notConfigured')
                        )
                      }
                      actions={
                        rotatedWebhookUrl ? (
                          <CopyValueButton value={rotatedWebhookUrl} locale={locale} />
                        ) : gitView?.webhook?.url ? (
                          <CopyValueButton value={new URL(gitView.webhook.url, window.location.origin).href} locale={locale} />
                        ) : undefined
                      }
                    />

                    <div className="flex flex-wrap items-center gap-2 pt-2">
                      <Button
                        variant="primary"
                        leadingIcon={<Rocket className="size-4" />}
                        disabled={actionBusy || selectedRepo.dirty || !selectedRepo.head}
                        onClick={() => { void handleDeploy(selectedRepo.path) }}
                      >
                        {translate(locale, 'xpanelFiles.gitDeployments.deployHead')}
                      </Button>
                      <Button
                        variant="secondary"
                        leadingIcon={<Webhook className="size-4" />}
                        disabled={actionBusy}
                        onClick={() => setConfirmOp({ op: 'webhook-rotate', path: selectedRepo.path })}
                      >
                        {translate(locale, 'xpanelFiles.gitDeployments.rotateWebhookToken')}
                      </Button>
                    </div>

                    {(gitView?.releases?.length ?? 0) > 0 && (
                      <div className="flex flex-wrap items-end gap-3 pt-2 border-t border-line">
                        <div className="flex-1 min-w-[200px]">
                          <Field label={translate(locale, 'xpanelFiles.gitDeployments.rollbackRecordedRelease')}>
                            {({ id }) => (
                              <Select
                                id={id}
                                value={rollbackCommit}
                                onValueChange={setRollbackCommit}
                                options={(gitView?.releases ?? []).map(rel => ({
                                  value: rel.commit,
                                  label: `${rel.commit.slice(0, 12)} · ${formatDateTime(rel.at, locale)}`,
                                }))}
                              />
                            )}
                          </Field>
                        </div>
                        <Button
                          variant="secondary"
                          leadingIcon={<RotateCcw className="size-3.5" />}
                          disabled={actionBusy || selectedRepo.dirty || !rollbackCommit}
                          onClick={() => setConfirmOp({ op: 'rollback', path: selectedRepo.path, targetCommit: rollbackCommit })}
                        >
                          {translate(locale, 'xpanelFiles.gitDeployments.rollback')}
                        </Button>
                      </div>
                    )}
                  </CardBody>
                </Card>
              </Columns>

              {/* Commits, Tree Explorer, Search & SSH Deploy Keys */}
              <Tabs
                value={viewerTab}
                onValueChange={(next) => {
                  setViewerTab(next)
                  if (next === 'files' && !treeResult) {
                    void loadGitTree('')
                  }
                }}
                items={[
                  {
                    value: 'commits',
                    label: translate(locale, 'xpanelFiles.gitDeployments.recentCommits'),
                    content: (
                      <DataTable
                        rows={selectedRepo.commits}
                        columns={[
                          {
                            id: 'hash',
                            header: translate(locale, 'xpanelFiles.gitDeployments.commit'),
                            mobileRole: 'metric',
                            cell: row => (
                              <span className="inline-flex items-center gap-1.5 font-mono text-[12px] text-accent">
                                <GitCommitHorizontal className="size-3.5" aria-hidden="true" />
                                <Bdi>{row.hash.slice(0, 12)}</Bdi>
                              </span>
                            ),
                          },
                          {
                            id: 'subject',
                            header: translate(locale, 'xpanelFiles.gitDeployments.message'),
                            mobileRole: 'primary',
                            cell: row => <span className="text-[13px] text-text">{row.subject}</span>,
                          },
                          {
                            id: 'at',
                            header: translate(locale, 'xpanelFiles.gitDeployments.date'),
                            sortValue: row => row.at,
                            mobileRole: 'secondary',
                            cell: row => (
                              <Bdi className="text-[13px] text-muted tabular-nums" data-ds-ts="true">
                                {formatDateTime(row.at, locale)}
                              </Bdi>
                            ),
                          },
                        ]}
                        getRowId={row => row.hash}
                        getRowLabel={row => row.subject}
                        searchable={false}
                        pageSize={25}
                        emptyTitle={translate(locale, 'xpanelFiles.gitDeployments.noCommitsYet')}
                      />
                    ),
                  },
                  {
                    value: 'files',
                    label: translate(locale, 'xpanelFiles.gitDeployments.browseTree'),
                    content: (
                      <div className="space-y-6">
                        {viewerBusy && !treeResult ? (
                          <FilesTableLoading rows={4} columns={3} />
                        ) : (
                          <DataTable
                            key={treeResult?.dir ?? ''}
                            rows={treeResult?.entries ?? []}
                            columns={[
                              {
                                id: 'name',
                                header: translate(locale, 'xpanelFiles.common.name'),
                                mobileRole: 'primary',
                                cell: entry => {
                                  const path = treeResult?.dir ? `${treeResult.dir}/${entry.name}` : entry.name
                                  return entry.kind === 'tree' ? (
                                    <button
                                      type="button"
                                      onClick={() => {
                                        void loadGitTree(path)
                                      }}
                                      className="inline-flex items-center gap-2 font-mono text-[13px] font-semibold text-accent hover:underline cursor-pointer"
                                    >
                                      <Folder className="size-4" aria-hidden="true" />
                                      <Bdi>{`${entry.name}/`}</Bdi>
                                    </button>
                                  ) : (
                                    <button
                                      type="button"
                                      onClick={() => {
                                        void loadGitBlob(path)
                                      }}
                                      className="font-mono text-[13px] text-text hover:text-accent cursor-pointer"
                                    >
                                      <Bdi>{entry.name}</Bdi>
                                    </button>
                                  )
                                },
                              },
                              {
                                id: 'mode',
                                header: translate(locale, 'xpanelFiles.gitDeployments.mode'),
                                mobileRole: 'secondary',
                                cell: entry => <Bdi className="font-mono text-[12px] text-muted">{entry.mode}</Bdi>,
                              },
                              {
                                id: 'size',
                                header: translate(locale, 'xpanelFiles.common.size'),
                                align: 'end',
                                numeric: true,
                                mobileRole: 'metric',
                                cell: entry => (
                                  <Bdi className="text-[13px] text-text-2">
                                    {entry.sizeBytes === null ? '—' : formatBytes(entry.sizeBytes, locale)}
                                  </Bdi>
                                ),
                              },
                            ]}
                            getRowId={entry => entry.name}
                            searchable={false}
                            toolbarExtra={
                              <>
                                <Button
                                  variant="secondary"
                                  size="sm"
                                  leadingIcon={<ArrowUp className="size-3.5" />}
                                  disabled={!treeResult?.dir || viewerBusy}
                                  onClick={() => {
                                    const d = treeResult?.dir ?? ''
                                    const idx = d.lastIndexOf('/')
                                    void loadGitTree(idx < 0 ? '' : d.slice(0, idx))
                                  }}
                                >
                                  {translate(locale, 'xpanelFiles.common.up')}
                                </Button>
                                <Bdi className="font-mono text-[13px] text-text-2">{`/${treeResult?.dir ?? ''}`}</Bdi>
                                <Button variant="ghost" size="sm" loading={viewerBusy} onClick={() => { void loadGitTree(treeResult?.dir ?? '') }}>
                                  {t('common.refresh')}
                                </Button>
                              </>
                            }
                          />
                        )}

                        {blobResult && (
                          <Card className="space-y-2">
                            <div className="text-[13px] font-mono font-semibold text-text">
                              <Bdi>{blobResult.file}</Bdi>
                            </div>
                            <pre dir="ltr" className="rounded-control bg-code text-code-text p-4 font-mono text-[12px] leading-[18px] overflow-x-auto max-h-80">
                              {blobResult.state === 'text'
                                ? (blobResult.text ?? '')
                                : blobResult.state === 'binary'
                                  ? translate(locale, 'xpanelFiles.gitDeployments.binaryFilePreviewUnavailable')
                                  : translate(locale, 'xpanelFiles.gitDeployments.fileExceedsInlinePreviewLimit')}
                            </pre>
                          </Card>
                        )}
                      </div>
                    ),
                  },
                  {
                    value: 'search',
                    label: translate(locale, 'xpanelFiles.gitDeployments.codeSearch'),
                    content: (
                      <Card className="space-y-4">
                        <div className="flex flex-wrap items-end gap-3">
                          <div className="flex-1 min-w-[220px]">
                            <Field label={translate(locale, 'xpanelFiles.gitDeployments.searchRepositoryText')}>
                              {({ id }) => (
                                <Input
                                  id={id}
                                  value={grepQuery}
                                  onChange={e => setGrepQuery(e.target.value)}
                                  placeholder="function"
                                  technicalLtr
                                />
                              )}
                            </Field>
                          </div>
                          <Button
                            variant="primary"
                            leadingIcon={<Search className="size-4" />}
                            loading={viewerBusy}
                            disabled={!grepQuery.trim() || viewerBusy}
                            onClick={() => {
                              void runGitSearch()
                            }}
                          >
                            {t('common.search')}
                          </Button>
                        </div>

                        {grepResult && (
                          <DataTable
                            rows={grepResult.matches}
                            columns={[
                              {
                                id: 'file',
                                header: translate(locale, 'xpanelFiles.gitDeployments.file'),
                                mobileRole: 'primary',
                                cell: row => <Bdi className="font-mono text-[12px] font-semibold">{`${row.file}:${row.line}`}</Bdi>,
                              },
                              {
                                id: 'text',
                                header: translate(locale, 'xpanelFiles.gitDeployments.match'),
                                mobileRole: 'secondary',
                                cell: row => <Bdi className="font-mono text-[12px] text-text-2">{row.text}</Bdi>,
                              },
                            ]}
                            getRowId={row => `${row.file}:${row.line}:${row.text.slice(0, 16)}`}
                            searchable={false}
                            pageSize={25}
                            emptyTitle={translate(locale, 'xpanelFiles.gitDeployments.noMatchesFound')}
                          />
                        )}
                      </Card>
                    ),
                  },
                  {
                    value: 'ssh',
                    label: translate(locale, 'xpanelFiles.gitDeployments.sshDeployKeys'),
                    content: (
                      <Card>
                        <CardHeader
                          title={translate(locale, 'xpanelFiles.gitDeployments.accountSshKeys')}
                          subtitle={translate(locale, 'xpanelFiles.gitDeployments.publicSshKeysAuthorizedHosting')}
                          actions={
                            sshView ? (
                              <StatusBadge
                                tone="info"
                                label={`${formatNumber(sshView.capacity.used, locale)} / ${formatNumber(sshView.capacity.maxKeys, locale)}`}
                                icon={<KeyRound className="size-3.5" />}
                              />
                            ) : undefined
                          }
                        />
                        <CardBody className="space-y-4">
                          {sshView ? (
                            <>
                              {sshView.keys.length > 0 ? (
                                <ScrollRegion
                                  label={translate(locale, 'xpanelFiles.gitDeployments.accountSshKeys')}
                                  count={shownKeys.length}
                                  query={keyQuery}
                                  onQuery={setKeyQuery}
                                >
                                  <div className="space-y-2">
                                    {shownKeys.map(k => (
                                      <div
                                        key={k.fingerprint}
                                        className="rounded-control border border-line px-3 py-2 flex flex-wrap items-center justify-between gap-3"
                                      >
                                        <div className="min-w-0 space-y-0.5">
                                          <div className="flex flex-wrap items-center gap-2">
                                            <Bdi className="font-mono text-[13px] font-semibold text-text">{k.comment || k.type}</Bdi>
                                            <StatusBadge tone="neutral" label={k.type} />
                                          </div>
                                          <Bdi className="font-mono text-[12px] text-muted block truncate">{k.fingerprint}</Bdi>
                                        </div>
                                        <Button
                                          variant="ghost"
                                          size="sm"
                                          className="text-bad hover:bg-bad-soft"
                                          disabled={!sshView.capabilities.canRemove}
                                          onClick={() => setDeleteKeyFp(k.fingerprint)}
                                        >
                                          {t('common.delete')}
                                        </Button>
                                      </div>
                                    ))}
                                  </div>
                                </ScrollRegion>
                              ) : (
                                <p className="text-[13px] text-muted">
                                  {translate(locale, 'xpanelFiles.gitDeployments.noSshKeysAuthorizedYet')}
                                </p>
                              )}

                              <div className="pt-3 border-t border-line space-y-3">
                                <Field label={translate(locale, 'xpanelFiles.gitDeployments.addPublicSshKey')}>
                                  {({ id }) => (
                                    <textarea
                                      id={id}
                                      rows={3}
                                      dir="ltr"
                                      value={newSshKey}
                                      onChange={e => setNewSshKey(e.target.value)}
                                      placeholder="ssh-ed25519 AAAA..."
                                      className="ds-input font-mono text-[12px] leading-[18px]"
                                    />
                                  )}
                                </Field>
                                {sshError && <ErrorState failedAction={translate(locale, 'xpanelFiles.gitDeployments.addSshKey')} message={sshError} />}
                                <Button
                                  variant="secondary"
                                  size="sm"
                                  loading={sshBusy}
                                  disabled={!sshView.capabilities.canAdd || !newSshKey.trim() || sshBusy}
                                  onClick={() => {
                                    void handleAddSshKey()
                                  }}
                                >
                                  {translate(locale, 'xpanelFiles.gitDeployments.addSshKey')}
                                </Button>
                              </div>
                            </>
                          ) : sshReadProblem ? (
                            <FilesLoadError error={sshReadProblem} onRetry={loadGitList} />
                          ) : (
                            <p className="text-[13px] text-muted">
                              {translate(locale, 'xpanelFiles.gitDeployments.sshKeyManagementUnavailableAccount')}
                            </p>
                          )}
                        </CardBody>
                      </Card>
                    ),
                  },
                ].filter(item => (canBrowseFiles || (item.value !== 'files' && item.value !== 'search')) && !(keysClosed && item.value === 'ssh'))}
              />
            </div>
          )}
        </>
      )}

      {/* Create / Clone Repository Dialog */}
      <Dialog
        open={createOpen}
        onOpenChange={(open) => {
          if (!createBusy) setCreateOpen(open)
        }}
        title={translate(locale, 'xpanelFiles.gitDeployments.createCloneRepository')}
        description={translate(locale, 'xpanelFiles.gitDeployments.targetFolderMustInsideExisting')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setCreateOpen(false)} disabled={createBusy}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={createBusy} onClick={() => { void handleCreateOrClone() }}>
              {createMode === 'clone' ? translate(locale, 'xpanelFiles.gitDeployments.cloneRepository') : translate(locale, 'xpanelFiles.gitDeployments.createRepositoryButton')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={translate(locale, 'xpanelFiles.gitDeployments.setupMode')}>
            {({ id }) => (
              <Select
                id={id}
                value={createMode}
                onValueChange={val => setCreateMode(val as 'clone' | 'init')}
                options={[
                  { value: 'clone', label: translate(locale, 'xpanelFiles.gitDeployments.clonePublicHttpsRepository') },
                  { value: 'init', label: translate(locale, 'xpanelFiles.gitDeployments.initializeEmptyRepository') },
                ]}
              />
            )}
          </Field>

          <FolderPathField
            label={translate(locale, 'xpanelFiles.gitDeployments.repositoryPath')}
            required
            hint={translate(locale, 'xpanelFiles.gitDeployments.exampleRepositoriesMysite')}
            expect="new"
            value={repoPath}
            onChange={setRepoPath}
            placeholder="repositories/my-site"
            autoFocus
          />

          {createMode === 'clone' ? (
            <Field
              label={translate(locale, 'xpanelFiles.gitDeployments.publicHttpsCloneUrl')}
              required
              hint={translate(locale, 'xpanelFiles.gitDeployments.credentialsCustomPortsLocalHostnames')}
            >
              {({ id, describedBy }) => (
                <Input
                  id={id}
                  type="url"
                  value={repoUrl}
                  onChange={e => setRepoUrl(e.target.value)}
                  aria-describedby={describedBy}
                  placeholder="https://github.com/org/repo.git"
                  technicalLtr
                />
              )}
            </Field>
          ) : (
            <Field label={translate(locale, 'xpanelFiles.gitDeployments.initialBranch')} required>
              {({ id }) => (
                <Input
                  id={id}
                  value={initialBranch}
                  onChange={e => setInitialBranch(e.target.value)}
                  placeholder="main"
                  technicalLtr
                />
              )}
            </Field>
          )}

          {createError && <ErrorState message={createError} />}
        </div>
      </Dialog>

      {/* Confirm Remove / Rollback / Rotate Webhook */}
      <ConfirmDialog
        reversible={confirmOp?.op !== 'webhook-rotate'}
        open={confirmOp !== null}
        onOpenChange={(open) => {
          if (!open) setConfirmOp(null)
        }}
        title={
          confirmOp?.op === 'rollback' ? translate(locale, 'xpanelFiles.gitDeployments.rollbackRelease')
            : confirmOp?.op === 'webhook-rotate' ? translate(locale, 'xpanelFiles.gitDeployments.rotateWebhookTokenTitle')
              : translate(locale, 'xpanelFiles.gitDeployments.removeRepositoryList')
        }
        description={
          confirmOp?.op === 'rollback'
            ? translate(locale, 'xpanelFiles.gitDeployments.deploymentTasksCommitTargetcommitRun', { targetCommit: confirmOp.targetCommit.slice(0, 12) })
            : confirmOp?.op === 'webhook-rotate'
              ? translate(locale, 'xpanelFiles.gitDeployments.newWebhookUrlMadeOld')
              : translate(locale, 'xpanelFiles.gitDeployments.repositoryLeavesListFilesStay')
        }
        targetLabel={confirmOp?.path ?? ''}
        confirmLabel={
          confirmOp?.op === 'rollback' ? translate(locale, 'xpanelFiles.gitDeployments.rollback')
            : confirmOp?.op === 'webhook-rotate' ? translate(locale, 'xpanelFiles.gitDeployments.rotateToken')
              : translate(locale, 'xpanelFiles.gitDeployments.remove')
        }
        destructive={confirmOp?.op === 'remove'}
        onConfirm={() => confirmOp ? runGitOp(confirmOp) : undefined}
      />

      <ConfirmDialog
        reversible={false}
        open={deleteKeyFp !== null}
        onOpenChange={(open) => {
          if (!open) setDeleteKeyFp(null)
        }}
        title={translate(locale, 'xpanelFiles.gitDeployments.removeSshDeployKey')}
        description={translate(locale, 'xpanelFiles.gitDeployments.whoeverUsesKeyNoLonger')}
        targetLabel={deleteKeyFp ?? ''}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={handleRemoveSshKey}
      />
    </div>
  )
}
