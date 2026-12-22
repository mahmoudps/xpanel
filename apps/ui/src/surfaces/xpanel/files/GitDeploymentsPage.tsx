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
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { ApiError, apiDelete, apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatBytes, formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import {
  bi,
  CopyValueButton,
  FactRow,
  FilesCardLoading,
  FilesLoadError,
  FilesTableLoading,
  formatApiError,
  useFilePageMeta,
  type WorkspacePageProps,
} from './shared.tsx'
import { FolderPathField } from './FolderPathField.tsx'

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
  const { me } = useAuth()
  const canBrowseFiles = !me?.disabledFeatures?.includes('gitweb')

  // The repository the user inspected; a ref so a reload right after choosing reads it.
  const selectedPathRef = useRef('')
  // The last inspect failure, read by inspectRepository after its reload.
  const inspectErrorRef = useRef<unknown>(null)
  const { data, loading, error: rawLoadError, reload: loadGitList } = useLiveResource(async (signal) => {
    const [res, sshRes] = await Promise.all([
      apiGet<AccountGitView>('/api/account/git', { signal }),
      apiGet<AccountSshView>('/api/account/ssh/keys', { silentAuth: true, signal })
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
  }, { topics: ['state', 'job'] })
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
        title: bi(locale, 'Could not inspect repository', 'تعذر فحص المستودع'),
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
      setCreateError(bi(locale, 'Enter a valid repository path relative to home (for example repositories/app).', 'أدخل مسار مستودع صالحاً نسبياً للمجلد الرئيسي.'))
      return
    }
    if (createMode === 'clone' && !isValidGitHttpsUrl(repoUrl.trim())) {
      setCreateError(bi(locale, 'Enter a valid public HTTPS repository URL without credentials or query parameters.', 'أدخل رابط HTTPS عام صالح للمستودع.'))
      return
    }
    if (createMode === 'init' && !GIT_BRANCH_RE.test(initialBranch.trim())) {
      setCreateError(bi(locale, 'Enter a valid branch name (for example main).', 'أدخل اسم فرع صالحاً (مثل main).'))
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
          ? bi(locale, 'Repository cloned', 'تم استنساخ المستودع')
          : bi(locale, 'Repository initialized', 'تم تهيئة المستودع'),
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
          ? bi(locale, 'Branch switched', 'تم تبديل الفرع')
          : bi(locale, 'Pulled latest changes', 'تم سحب أحدث التغييرات'),
        tone: 'ok',
      })
    } catch (err) {
      pushToast({
        title: bi(locale, 'Git operation failed', 'فشلت عملية Git'),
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
        ? bi(locale, 'Deployment succeeded', 'تم النشر بنجاح')
        : request.op === 'rollback'
          ? bi(locale, 'Rollback succeeded', 'تم التراجع بنجاح')
          : request.op === 'webhook-rotate'
            ? bi(locale, 'Webhook URL rotated', 'تم تدوير رابط Webhook')
            : bi(locale, 'Repository removed from list', 'تمت إزالة المستودع من القائمة'),
      tone: 'ok',
    })
  }

  const handleDeploy = async (path: string) => {
    if (actionBusy) return
    setActionBusy(true)
    try {
      await runGitOp({ op: 'deploy', path })
    } catch (err) {
      pushToast({ title: bi(locale, 'Deployment failed', 'فشل النشر'), description: formatApiError(err, locale).message, tone: 'bad' })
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
      pushToast({ title: bi(locale, 'Could not load repository files', 'تعذر تحميل ملفات المستودع'), description: formatApiError(err, locale).message, tone: 'bad' })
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
      pushToast({ title: bi(locale, 'Search failed', 'فشل البحث'), description: formatApiError(err, locale).message, tone: 'bad' })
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
      pushToast({ title: bi(locale, 'SSH deploy key added', 'تمت إضافة مفتاح SSH'), tone: 'ok' })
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
    pushToast({ title: bi(locale, 'SSH key removed', 'تمت إزالة مفتاح SSH'), tone: 'ok' })
  }

  const repoRows = useMemo(
    () => (gitView?.repositories ?? []).map(path => ({ path })),
    [gitView],
  )

  const repoColumns = useMemo<DataTableColumn<{ readonly path: string }>[]>(() => [
    {
      id: 'path',
      header: bi(locale, 'Repository path', 'مسار المستودع'),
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
          return <StatusBadge tone="neutral" label={bi(locale, 'Registered', 'مسجل')} />
        }
        return (
          <StatusBadge
            tone={gitView.selected.dirty ? 'warn' : 'ok'}
            label={
              gitView.selected.dirty
                ? bi(locale, `${formatNumber(gitView.selected.changedFiles, locale)} modified`, `${formatNumber(gitView.selected.changedFiles, locale)} معدل`)
                : gitView.selected.branch
            }
          />
        )
      },
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <div className="inline-flex items-center justify-end gap-2">
          <Button
            variant={gitView?.selected?.path === row.path ? 'primary' : 'secondary'}
            size="sm"
            loading={actionBusy && gitView?.selected?.path === row.path}
            onClick={() => {
              void inspectRepository(row.path)
            }}
          >
            {bi(locale, 'Inspect', 'فحص')}
          </Button>
          <Button
            variant="ghost"
            size="sm"
            className="text-bad hover:bg-bad-soft"
            aria-label={bi(locale, `Remove ${row.path}`, `إزالة ${row.path}`)}
            onClick={() => setConfirmOp({ op: 'remove', path: row.path })}
          >
            <Trash2 className="size-3.5" />
          </Button>
        </div>
      ),
    },
  ], [locale, t, gitView, actionBusy, inspectRepository])

  const selectedRepo = gitView?.selected ?? null

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          <div className="inline-flex flex-wrap items-center gap-2">
            <LiveReadState state={capabilityState} />
            {gitView && !gitView.nativeAvailable && (
              <StatusBadge tone="warn" label={bi(locale, 'Git runner unavailable', 'مشغل Git غير متاح')} />
            )}
          </div>
        }
        primaryAction={{
          label: bi(locale, 'Create repository', 'إنشاء مستودع'),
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
            getRowId={row => row.path}
            getRowLabel={row => row.path}
            searchable
            searchPlaceholder={bi(locale, 'Search repositories...', 'بحث في المستودعات...')}
            searchMatcher={(row, q) => row.path.toLowerCase().includes(q)}
            pageSize={25}
            emptyTitle={bi(locale, 'No Git repositories registered', 'لا توجد مستودعات Git مسجلة')}
            emptyDescription={bi(
              locale,
              'Clone a public HTTPS repository or initialize a new repository inside your account home.',
              'استنسخ مستودع HTTPS عاماً أو أنشئ مستودعاً جديداً داخل استضافتك.',
            )}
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
                {bi(locale, 'Create repository', 'إنشاء مستودع')}
              </Button>
            }
          />

          {selectedRepo && (
            <div className="space-y-6">
              <div className="grid grid-cols-1 lg:grid-cols-12 gap-6 items-start">
                {/* Repository Branch, Pull & Remote Controls */}
                <Card className="lg:col-span-6">
                  <CardHeader
                    title={<Bdi className="font-mono">{selectedRepo.path}</Bdi>}
                    subtitle={bi(locale, 'Branch switching and fast-forward pulls require a clean working tree.', 'يتطلب تبديل الفرع والسحب أن يكون المستودع نظيفاً.')}
                    actions={
                      <StatusBadge
                        tone={selectedRepo.dirty ? 'warn' : 'ok'}
                        label={selectedRepo.dirty ? bi(locale, 'Dirty tree', 'تغييرات غير محفوظة') : bi(locale, 'Clean', 'نظيف')}
                      />
                    }
                  />
                  <CardBody className="space-y-4">
                    <FactRow
                      label={bi(locale, 'Current branch & HEAD', 'الفرع الحالي وآخر إيداع')}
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
                      label={bi(locale, 'Origin remote', 'المصدر البعيد')}
                      value={selectedRepo.remote ? <Bdi className="font-mono text-[12px]">{selectedRepo.remote}</Bdi> : '—'}
                    />

                    <div className="flex flex-wrap items-end gap-3 pt-2">
                      <div className="flex-1 min-w-[180px]">
                        <Field label={bi(locale, 'Switch branch', 'تبديل الفرع')}>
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
                        {bi(locale, 'Checkout', 'تبديل')}
                      </Button>
                      <Button
                        variant="primary"
                        disabled={actionBusy || selectedRepo.dirty || !selectedRepo.head || !selectedRepo.remote}
                        onClick={() => {
                          void handleQuickGitAction('pull')
                        }}
                      >
                        {bi(locale, 'Pull (ff-only)', 'سحب التحديثات')}
                      </Button>
                    </div>
                  </CardBody>
                </Card>

                {/* Deploy & Webhook Controls */}
                <Card className="lg:col-span-6">
                  <CardHeader
                    title={bi(locale, 'Deployment & Webhook', 'النشر ورابط Webhook')}
                    subtitle={bi(locale, 'Executes deployment.tasks in .cpanel.yml inside your account jail.', 'ينفذ مهام deployment.tasks في ملف .cpanel.yml.')}
                  />
                  <CardBody className="space-y-4">
                    <FactRow
                      label={bi(locale, 'Last deployed release', 'آخر إصدار منشور')}
                      value={
                        gitView?.deployed ? (
                          <span className="inline-flex flex-wrap items-center gap-2">
                            <Bdi className="font-mono text-[13px]">{gitView.deployed.commit.slice(0, 12)}</Bdi>
                            <Bdi className="text-[12px] text-muted" data-ds-ts="true">
                              {formatDateTime(gitView.deployed.at, locale)}
                            </Bdi>
                          </span>
                        ) : (
                          bi(locale, 'Not deployed yet', 'لم يُنشر بعد')
                        )
                      }
                    />

                    <FactRow
                      label={bi(locale, 'Deploy webhook URL', 'رابط Webhook للنشر')}
                      value={
                        rotatedWebhookUrl ? (
                          <div className="space-y-1">
                            <Bdi className="font-mono text-[12px] text-ok break-all block">{rotatedWebhookUrl}</Bdi>
                            <span className="text-[12px] text-muted block">
                              {bi(locale, 'Copy this secret webhook URL now. The token is shown only once.', 'انسخ هذا الرابط الآن. يظهر الرمز السري مرة واحدة فقط.')}
                            </span>
                          </div>
                        ) : gitView?.webhook?.url ? (
                          <Bdi className="font-mono text-[12px]">
                            {new URL(gitView.webhook.url, window.location.origin).href}
                          </Bdi>
                        ) : (
                          bi(locale, 'Not configured', 'غير مهيأ')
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
                        {bi(locale, 'Deploy HEAD', 'نشر الإصدار الحالي')}
                      </Button>
                      <Button
                        variant="secondary"
                        leadingIcon={<Webhook className="size-4" />}
                        disabled={actionBusy}
                        onClick={() => setConfirmOp({ op: 'webhook-rotate', path: selectedRepo.path })}
                      >
                        {bi(locale, 'Rotate webhook token', 'تدوير رمز Webhook')}
                      </Button>
                    </div>

                    {(gitView?.releases?.length ?? 0) > 0 && (
                      <div className="flex flex-wrap items-end gap-3 pt-2 border-t border-line">
                        <div className="flex-1 min-w-[200px]">
                          <Field label={bi(locale, 'Rollback to recorded release', 'التراجع إلى إصدار مسجل')}>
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
                          {bi(locale, 'Rollback', 'تراجع')}
                        </Button>
                      </div>
                    )}
                  </CardBody>
                </Card>
              </div>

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
                    label: bi(locale, 'Recent commits', 'الإيداعات الأخيرة'),
                    content: (
                      <DataTable
                        rows={selectedRepo.commits}
                        columns={[
                          {
                            id: 'hash',
                            header: bi(locale, 'Commit', 'الإيداع'),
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
                            header: bi(locale, 'Message', 'الرسالة'),
                            mobileRole: 'primary',
                            cell: row => <span className="text-[13px] text-text">{row.subject}</span>,
                          },
                          {
                            id: 'at',
                            header: bi(locale, 'Date', 'التاريخ'),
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
                        emptyTitle={bi(locale, 'No commits yet', 'لا توجد إيداعات بعد')}
                      />
                    ),
                  },
                  {
                    value: 'files',
                    label: bi(locale, 'Browse tree', 'تصفح الملفات'),
                    content: (
                      <Card>
                        <CardBody className="space-y-4 pt-0">
                          <div className="flex flex-wrap items-center justify-between gap-2">
                            <div className="flex items-center gap-2">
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
                                {bi(locale, 'Up', 'أعلى')}
                              </Button>
                              <Bdi className="font-mono text-[13px] text-text-2">{`/${treeResult?.dir ?? ''}`}</Bdi>
                            </div>
                            <Button variant="ghost" size="sm" loading={viewerBusy} onClick={() => { void loadGitTree(treeResult?.dir ?? '') }}>
                              {t('common.refresh')}
                            </Button>
                          </div>

                          {viewerBusy && !treeResult ? (
                            <FilesCardLoading lines={4} />
                          ) : (
                            <div className="rounded-card border border-line overflow-hidden">
                              <table className="ds-table">
                                <thead>
                                  <tr>
                                    <th scope="col">{bi(locale, 'Name', 'الاسم')}</th>
                                    <th scope="col">{bi(locale, 'Mode', 'الوضع')}</th>
                                    <th scope="col" className="text-end">{bi(locale, 'Size', 'الحجم')}</th>
                                  </tr>
                                </thead>
                                <tbody>
                                  {(treeResult?.entries ?? []).slice(0, 25).map((entry) => {
                                    const full = treeResult?.dir ? `${treeResult.dir}/${entry.name}` : entry.name
                                    return (
                                      <tr key={full}>
                                        <td>
                                          {entry.kind === 'tree' ? (
                                            <button
                                              type="button"
                                              onClick={() => {
                                                void loadGitTree(full)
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
                                                void loadGitBlob(full)
                                              }}
                                              className="font-mono text-[13px] text-text hover:text-accent cursor-pointer"
                                            >
                                              <Bdi>{entry.name}</Bdi>
                                            </button>
                                          )}
                                        </td>
                                        <td><Bdi className="font-mono text-[12px] text-muted">{entry.mode}</Bdi></td>
                                        <td className="text-end tabular-nums">
                                          <Bdi className="text-[13px] text-text-2">
                                            {entry.sizeBytes === null ? '—' : formatBytes(entry.sizeBytes, locale)}
                                          </Bdi>
                                        </td>
                                      </tr>
                                    )
                                  })}
                                </tbody>
                              </table>
                            </div>
                          )}

                          {blobResult && (
                            <div className="space-y-2">
                              <div className="text-[13px] font-mono font-semibold text-text">
                                <Bdi>{blobResult.file}</Bdi>
                              </div>
                              <pre dir="ltr" className="rounded-control bg-code text-code-text p-4 font-mono text-[12px] leading-[18px] overflow-x-auto max-h-80">
                                {blobResult.state === 'text'
                                  ? (blobResult.text ?? '')
                                  : blobResult.state === 'binary'
                                    ? bi(locale, 'Binary file preview unavailable.', 'معاينة الملفات الثنائية غير متاحة.')
                                    : bi(locale, 'File exceeds inline preview limit.', 'الملف يتجاوز حد المعاينة.')}
                              </pre>
                            </div>
                          )}
                        </CardBody>
                      </Card>
                    ),
                  },
                  {
                    value: 'search',
                    label: bi(locale, 'Code search', 'بحث الشيفرة'),
                    content: (
                      <Card>
                        <CardBody className="space-y-4 pt-0">
                          <div className="flex flex-wrap items-end gap-3">
                            <div className="flex-1 min-w-[220px]">
                              <Field label={bi(locale, 'Search repository text', 'البحث في نصوص المستودع')}>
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
                                  header: bi(locale, 'File', 'الملف'),
                                  mobileRole: 'primary',
                                  cell: row => <Bdi className="font-mono text-[12px] font-semibold">{`${row.file}:${row.line}`}</Bdi>,
                                },
                                {
                                  id: 'text',
                                  header: bi(locale, 'Match', 'التطابق'),
                                  mobileRole: 'secondary',
                                  cell: row => <Bdi className="font-mono text-[12px] text-text-2">{row.text}</Bdi>,
                                },
                              ]}
                              getRowId={row => `${row.file}:${row.line}:${row.text.slice(0, 16)}`}
                              searchable={false}
                              pageSize={25}
                              emptyTitle={bi(locale, 'No matches found', 'لم يتم العثور على نتائج')}
                            />
                          )}
                        </CardBody>
                      </Card>
                    ),
                  },
                  {
                    value: 'ssh',
                    label: bi(locale, 'SSH deploy keys', 'مفاتيح نشر SSH'),
                    content: (
                      <Card>
                        <CardHeader
                          title={bi(locale, 'Account SSH keys', 'مفاتيح SSH للحساب')}
                          subtitle={bi(locale, 'Public SSH keys authorized for this hosting account.', 'مفاتيح SSH العامة المصرح بها لهذا الحساب.')}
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
                                <div className="space-y-2">
                                  {sshView.keys.map(k => (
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
                              ) : (
                                <p className="text-[13px] text-muted">
                                  {bi(locale, 'No SSH keys authorized yet.', 'لا توجد مفاتيح SSH مضافة بعد.')}
                                </p>
                              )}

                              <div className="pt-3 border-t border-line space-y-3">
                                <Field label={bi(locale, 'Add public SSH key', 'إضافة مفتاح SSH عام')}>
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
                                {sshError && <ErrorState message={sshError} />}
                                <Button
                                  variant="secondary"
                                  size="sm"
                                  loading={sshBusy}
                                  disabled={!sshView.capabilities.canAdd || !newSshKey.trim() || sshBusy}
                                  onClick={() => {
                                    void handleAddSshKey()
                                  }}
                                >
                                  {bi(locale, 'Add SSH key', 'إضافة مفتاح SSH')}
                                </Button>
                              </div>
                            </>
                          ) : sshReadProblem ? (
                            <FilesLoadError error={sshReadProblem} onRetry={loadGitList} />
                          ) : (
                            <p className="text-[13px] text-muted">
                              {bi(locale, 'SSH key management is unavailable on this account plan.', 'إدارة مفاتيح SSH غير متاحة في باقة هذا الحساب.')}
                            </p>
                          )}
                        </CardBody>
                      </Card>
                    ),
                  },
                ].filter(item => canBrowseFiles || (item.value !== 'files' && item.value !== 'search'))}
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
        title={bi(locale, 'Create or clone repository', 'إنشاء أو استنساخ مستودع')}
        description={bi(
          locale,
          'Target folder must be inside an existing parent directory in your account home.',
          'يجب أن يكون المجلد الهدف داخل مجلد أب موجود في استضافتك.',
        )}
        footer={
          <>
            <Button variant="secondary" onClick={() => setCreateOpen(false)} disabled={createBusy}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={createBusy} onClick={() => { void handleCreateOrClone() }}>
              {createMode === 'clone' ? bi(locale, 'Clone repository', 'استنساخ المستودع') : bi(locale, 'Create repository', 'إنشاء المستودع')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={bi(locale, 'Setup mode', 'طريقة الإنشاء')}>
            {({ id }) => (
              <Select
                id={id}
                value={createMode}
                onValueChange={val => setCreateMode(val as 'clone' | 'init')}
                options={[
                  { value: 'clone', label: bi(locale, 'Clone public HTTPS repository', 'استنساخ مستودع HTTPS عام') },
                  { value: 'init', label: bi(locale, 'Initialize empty repository', 'تهيئة مستودع جديد فارغ') },
                ]}
              />
            )}
          </Field>

          <FolderPathField
            label={bi(locale, 'Repository path', 'مسار المستودع')}
            required
            hint={bi(locale, 'Example: repositories/my-site', 'مثال: repositories/my-site')}
            expect="new"
            value={repoPath}
            onChange={setRepoPath}
            placeholder="repositories/my-site"
            autoFocus
          />

          {createMode === 'clone' ? (
            <Field
              label={bi(locale, 'Public HTTPS clone URL', 'رابط الاستنساخ HTTPS')}
              required
              hint={bi(locale, 'Credentials, custom ports, and local hostnames are refused.', 'يُرفض تضمين كلمات المرور أو المنافذ المخصصة.')}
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
            <Field label={bi(locale, 'Initial branch', 'الفرع الأولي')} required>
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
        reversible
        open={confirmOp !== null}
        onOpenChange={(open) => {
          if (!open) setConfirmOp(null)
        }}
        title={
          confirmOp?.op === 'rollback' ? bi(locale, 'Rollback to release?', 'التراجع إلى هذا الإصدار؟')
            : confirmOp?.op === 'webhook-rotate' ? bi(locale, 'Rotate webhook token?', 'تدوير رمز Webhook؟')
              : bi(locale, 'Remove repository from list?', 'إزالة المستودع من القائمة؟')
        }
        description={
          confirmOp?.op === 'rollback'
            ? bi(locale, `The deployment tasks of commit ${confirmOp.targetCommit.slice(0, 12)} run again and replace the deployed files. You can deploy HEAD again to go back.`, `تُنفَّذ مهام نشر الإيداع ${confirmOp.targetCommit.slice(0, 12)} من جديد وتحل ملفاته محل الملفات المنشورة. للرجوع انشر الإصدار الحالي مرة أخرى.`)
            : confirmOp?.op === 'webhook-rotate'
              ? bi(locale, 'A new webhook URL is made and the old one stops working at once. The old URL cannot be brought back.', 'يُنشأ رابط Webhook جديد ويتوقف الرابط السابق فورًا، ولا يمكن إعادته.')
              : bi(locale, 'The repository leaves this list. Its files stay on disk, and you can add it again.', 'يخرج المستودع من هذه القائمة، وتبقى ملفاته على القرص ويمكنك إضافته من جديد.')
        }
        targetLabel={confirmOp?.path ?? ''}
        confirmLabel={
          confirmOp?.op === 'rollback' ? bi(locale, 'Rollback', 'تراجع')
            : confirmOp?.op === 'webhook-rotate' ? bi(locale, 'Rotate token', 'تدوير الرمز')
              : bi(locale, 'Remove', 'إزالة')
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
        title={bi(locale, 'Remove SSH deploy key?', 'إزالة مفتاح SSH؟')}
        description={bi(locale, 'Whoever uses this key can no longer connect. This cannot be undone, but you can add the key again.', 'لن يتمكن من يستخدم هذا المفتاح من الاتصال. لا يمكن التراجع، لكن يمكنك إضافة المفتاح من جديد.')}
        targetLabel={deleteKeyFp ?? ''}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={handleRemoveSshKey}
      />
    </div>
  )
}
