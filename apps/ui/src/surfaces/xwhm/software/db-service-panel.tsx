import { Play, RefreshCw, RotateCw, Square, Trash2, Upload } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { Columns } from '../../../components/Columns.tsx'
import { CodeBlock } from '../../../components/index.ts'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { EmptyState } from '../../../components/EmptyState.tsx'
import { Field } from '../../../components/Field.tsx'
import { FolderPathField } from '../../xpanel/files/FolderPathField.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveFormNotice } from '../../../components/LiveFormNotice.tsx'
import { Select } from '../../../components/Select.tsx'
import { Skeleton } from '../../../components/Skeleton.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { formatBytes, formatDuration, formatNumber } from '../../../lib/formatters.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import {
  ApiErrorBanner,
  FactGrid,
  JobReceiptBanner,
  parseActionFailure,
  parseApiFailure,
  ServiceStateBadge,
  Tech,
  TimestampCell,
  type FactEntry,
  type ParsedApiFailure,
} from './shared.tsx'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

export type DbServiceEngine = 'redis' | 'mongodb' | 'postgresql' | 'mysql'

interface DbServiceBackupRow {
  readonly name: string
  readonly sizeBytes: number
  readonly modifiedAt: string
}

interface MongoDbRow {
  readonly name: string
  readonly sizeBytes: number
  readonly users?: readonly string[]
}

interface RedisKeyRow {
  readonly key: string | null
  readonly type: string
  readonly length: number | null
  readonly ttlSeconds: number | null
  readonly value: string | null
  readonly truncated?: boolean
}

interface DbServicePayload {
  readonly installed?: boolean
  /** What this server's agent can change: service control, the settings form, and every other file or data action. */
  readonly actions?: { readonly control: boolean; readonly settings?: boolean; readonly manage: boolean }
  readonly version?: string | null
  readonly passwordConfigured?: boolean
  readonly admin?: string | null
  readonly service?: {
    readonly unit?: string
    readonly active?: string
    readonly enabled?: string
  } | null
  readonly runtime?: {
    readonly state?: string
    readonly version?: string | null
    readonly usedMemory?: number
    readonly connectedClients?: number
    readonly maxclients?: number
    readonly snapshots?: boolean
    readonly databases?: number | readonly MongoDbRow[]
    readonly keyspace?: readonly { readonly db: number; readonly keys: number }[]
  } | null
  readonly config?: {
    readonly path?: string | null
    readonly state?: string
    readonly facts?: Record<string, unknown> | null
  } | null
  readonly files?: {
    readonly data?: string | null
  } | null
  readonly listenCheck?: {
    readonly skipNetworking?: boolean
    readonly bindAddress?: string | null
    readonly port?: number | null
  } | null
  readonly settings?: Record<string, { readonly value?: unknown; readonly unit?: unknown } | undefined> | null
  readonly backups?: readonly DbServiceBackupRow[]
}

interface VersionsPayload {
  readonly current?: string | null
  readonly available?: readonly string[]
}

interface PendingConfirm {
  readonly title: string
  readonly description: string
  readonly targetLabel: string
  readonly reversible: boolean
  readonly destructive?: boolean
  readonly confirmLabel?: string
  readonly onConfirm: () => Promise<void>
}

function parseRedisMb(value: unknown): string {
  const match = /^([0-9]+)(k|kb|m|mb|g|gb)?$/i.exec(String(value ?? '0').trim())
  if (!match) return '0'
  const multipliers: Record<string, number> = {
    k: 1e3,
    kb: 1024,
    m: 1e6,
    mb: 1048576,
    g: 1e9,
    gb: 1073741824,
  }
  const unit = multipliers[(match[2] ?? '').toLowerCase()] ?? 1
  const bytes = Number(match[1]) * unit
  if (bytes === 0) return '0'
  return String(Math.max(1, Math.round(bytes / 1048576)))
}

function parsePgSize(setting: { readonly value?: unknown; readonly unit?: unknown } | undefined): string {
  if (!setting) return ''
  const kib = Number(setting.value) * (setting.unit === '8kB' ? 8 : 1)
  if (!Number.isFinite(kib) || kib <= 0) return ''
  return kib % 1024 === 0 ? `${kib / 1024}MB` : `${kib}kB`
}

const defaultSettings = {
  redisPort: '6379',
  redisMaxMem: '256',
  redisMaxClients: '10000',
  redisPolicy: 'noeviction',
  redisPersistence: 'rdb',
  redisRemote: false,
  mongoPort: '27017',
  mongoBindIp: '127.0.0.1',
  mysqlPort: '3306',
  mysqlBind: '127.0.0.1',
  mysqlSkipNet: false,
  pgPort: '5432',
  pgMaxConn: '100',
  pgSharedBuffers: '128MB',
  pgWorkMem: '4MB',
  pgMaintWorkMem: '64MB',
  pgEffCache: '512MB',
  pgLogMinDuration: '-1',
}

export function DbServicePanel({
  engine,
  locale,
  onChanged,
}: {
  readonly engine: DbServiceEngine
  readonly locale: LocaleCode
  readonly onChanged?: () => void
}) {
  const { pushToast } = useToast()
  const base = `/api/server/databases/services/${engine}`

  const [busy, setBusy] = useState(false)
  const [actionError, setError] = useState<ParsedApiFailure | null>(null)
  const [chosenVersion, setTargetVersion] = useState('')
  const [jobReceipt, setJobReceipt] = useState<{ id: string; message: string } | null>(null)
  const [confirmState, setConfirmState] = useState<PendingConfirm | null>(null)

  // Settings state
  const [redisPassword, setRedisPassword] = useState('')

  // Redis key explorer state
  const [redisDb, setRedisDb] = useState('0')
  const [redisMatch, setRedisMatch] = useState('')
  const [redisKeys, setRedisKeys] = useState<readonly RedisKeyRow[]>([])
  const [redisCursor, setRedisCursor] = useState('0')
  const [keyName, setKeyName] = useState('')
  const [keyValue, setKeyValue] = useState('')
  const [keyTtl, setKeyTtl] = useState('')

  // MongoDB state
  const [newDbName, setNewDbName] = useState('')
  const [newDbUser, setNewDbUser] = useState('')
  const [newDbPass, setNewDbPass] = useState('')
  const [importFile, setImportFile] = useState<File | null>(null)
  const [uploadPercent, setUploadPercent] = useState<number | null>(null)

  // MySQL / PostgreSQL settings state
  const [mysqlPreviewDiff, setMysqlPreviewDiff] = useState<string | null>(null)

  const [pgDataTarget, setPgDataTarget] = useState('')

  // Config / HBA file editor & log state
  const [fileText, setFileText] = useState('')
  const [filePath, setFilePath] = useState<string | null>(null)
  const [fileRevision, setFileRevision] = useState('')
  const [hbaText, setHbaText] = useState('')
  const [hbaPath, setHbaPath] = useState<string | null>(null)
  const [hbaRevision, setHbaRevision] = useState('')
  const [logLines, setLogLines] = useState<readonly string[] | null>(null)
  const [logPath, setLogPath] = useState<string | null>(null)

  const { data: loaded, loading, error: loadError, reload } = useLiveResource(
    async (signal) => {
      const payload = await apiGet<DbServicePayload>(base, { signal })
      let versions: VersionsPayload | null = null
      if ((engine === 'redis' || engine === 'postgresql') && payload.installed !== false) {
        try {
          versions = await apiGet<VersionsPayload>(`${base}/versions`, { signal })
        } catch {
          versions = null
        }
      }
      return { payload, versions }
    },
    { topics: ['state', 'job', 'host:services'], deps: [base, engine] },
  )
  const data = loaded?.payload ?? null
  const versions = loaded?.versions ?? null
  const error = actionError ?? (loadError ? parseApiFailure(loadError, locale) : null)
  const load = useCallback(async () => {
    setError(null)
    await reload()
  }, [reload])

  const savedSettings = useMemo(() => {
    if (!data) return null
    const facts = data.config?.facts ?? {}
    const runtime = data.runtime ?? {}
    const settings = data.settings ?? {}
    const next = { ...defaultSettings }
    if (engine === 'redis') {
      if (facts.port !== undefined && facts.port !== null) next.redisPort = String(facts.port)
      if (facts.maxmemory !== undefined) next.redisMaxMem = parseRedisMb(facts.maxmemory)
      if (runtime.maxclients !== undefined) next.redisMaxClients = String(runtime.maxclients)
      if (typeof facts.maxmemoryPolicy === 'string') next.redisPolicy = facts.maxmemoryPolicy
      next.redisPersistence = facts.appendOnly === 'yes' ? 'aof' : runtime.snapshots === false ? 'none' : 'rdb'
      next.redisRemote =
        Array.isArray(facts.bind) && facts.bind.some(item => !/^-?(?:127\.0\.0\.1|::1)$/.test(String(item)))
    } else if (engine === 'mongodb') {
      next.mongoPort = String(facts.port ?? 27017)
      next.mongoBindIp = String(facts.bindIp ?? '127.0.0.1')
    } else if (engine === 'mysql') {
      if (settings.port?.value !== undefined && settings.port?.value !== null) {
        next.mysqlPort = String(settings.port.value)
      }
      if (settings.bind_address?.value !== undefined && settings.bind_address?.value !== null) {
        next.mysqlBind = String(settings.bind_address.value)
      }
      const skip = settings.skip_networking?.value
      next.mysqlSkipNet = skip === true || skip === 'ON' || skip === 'on' || skip === '1' || skip === 1
    } else if (engine === 'postgresql') {
      if (settings.port?.value !== undefined) next.pgPort = String(settings.port.value)
      if (settings.max_connections?.value !== undefined) next.pgMaxConn = String(settings.max_connections.value)
      if (settings.log_min_duration_statement?.value !== undefined) {
        next.pgLogMinDuration = String(settings.log_min_duration_statement.value)
      }
      if (settings.shared_buffers) next.pgSharedBuffers = parsePgSize(settings.shared_buffers)
      if (settings.work_mem) next.pgWorkMem = parsePgSize(settings.work_mem)
      if (settings.maintenance_work_mem) next.pgMaintWorkMem = parsePgSize(settings.maintenance_work_mem)
      if (settings.effective_cache_size) next.pgEffCache = parsePgSize(settings.effective_cache_size)
    }
    return next
  }, [data, engine])
  const settingsForm = useLiveForm(savedSettings, defaultSettings)
  const {
    redisPort, redisMaxMem, redisMaxClients, redisPolicy, redisPersistence, redisRemote,
    mongoPort, mongoBindIp,
    mysqlPort, mysqlBind, mysqlSkipNet,
    pgPort, pgMaxConn, pgSharedBuffers, pgWorkMem, pgMaintWorkMem, pgEffCache, pgLogMinDuration,
  } = settingsForm.values
  // Read-only here (Database Tuning owns it), so it follows the live value directly.
  const mysqlMaxConnValue = data?.settings?.max_connections?.value
  const mysqlMaxConn = mysqlMaxConnValue !== undefined && mysqlMaxConnValue !== null ? String(mysqlMaxConnValue) : ''
  const setRedisPort = (v: string) => settingsForm.set('redisPort', v)
  const setRedisMaxMem = (v: string) => settingsForm.set('redisMaxMem', v)
  const setRedisMaxClients = (v: string) => settingsForm.set('redisMaxClients', v)
  const setRedisPolicy = (v: string) => settingsForm.set('redisPolicy', v)
  const setRedisPersistence = (v: string) => settingsForm.set('redisPersistence', v)
  const setRedisRemote = (v: boolean) => settingsForm.set('redisRemote', v)
  const setMongoPort = (v: string) => settingsForm.set('mongoPort', v)
  const setMongoBindIp = (v: string) => settingsForm.set('mongoBindIp', v)
  const setMysqlPort = (v: string) => settingsForm.set('mysqlPort', v)
  const setMysqlBind = (v: string) => settingsForm.set('mysqlBind', v)
  const setMysqlSkipNet = (v: boolean) => settingsForm.set('mysqlSkipNet', v)
  const setPgPort = (v: string) => settingsForm.set('pgPort', v)
  const setPgMaxConn = (v: string) => settingsForm.set('pgMaxConn', v)
  const setPgSharedBuffers = (v: string) => settingsForm.set('pgSharedBuffers', v)
  const setPgWorkMem = (v: string) => settingsForm.set('pgWorkMem', v)
  const setPgMaintWorkMem = (v: string) => settingsForm.set('pgMaintWorkMem', v)
  const setPgEffCache = (v: string) => settingsForm.set('pgEffCache', v)
  const setPgLogMinDuration = (v: string) => settingsForm.set('pgLogMinDuration', v)

  const runAction = useCallback(
    async (
      work: () => Promise<unknown>,
      successTitle: string,
      reread = true,
    ) => {
      setBusy(true)
      setError(null)
      try {
        const res = await work()
        const rec = res && typeof res === 'object' ? (res as { job?: { id?: string; referenceCode?: string | null } }) : null
        if (rec?.job?.id) {
          setJobReceipt({
            id: rec.job.id,
            message: translate(locale, 'xwhmSoftware.dbServicePanel.jobSubmittedRefreshAfterCompletion'),
          })
        }
        pushToast({ title: successTitle, tone: 'ok' })
        if (reread) {
          await load()
          onChanged?.()
        }
      } catch (err) {
        setError(parseActionFailure(err, locale))
      } finally {
        setBusy(false)
      }
    },
    [load, locale, onChanged, pushToast],
  )

  const handleServiceControl = (action: 'start' | 'stop' | 'restart' | 'enable' | 'disable') => {
    const exec = async () => {
      await runAction(
        () => apiPost(`${base}/control`, { action }),
        translate(locale, 'xwhmSoftware.dbServicePanel.serviceStateUpdated'),
      )
    }
    if (action === 'stop' || action === 'restart') {
      setConfirmState({
        title: action === 'stop' ? translate(locale, 'xwhmSoftware.dbServicePanel.stopDatabaseService') : translate(locale, 'xwhmSoftware.dbServicePanel.restartDatabaseService'),
        targetLabel: data?.service?.unit ?? engine,
        reversible: action === 'stop',
        description:
          action === 'stop'
            ? translate(locale, 'xwhmSoftware.dbServicePanel.sitesProgramsUseStopWorking')
            : translate(locale, 'xwhmSoftware.dbServicePanel.connectedClientsLoseTheirConnection'),
        destructive: action === 'stop',
        confirmLabel: action === 'stop' ? translate(locale, 'xwhmSoftware.common.stop') : translate(locale, 'xwhmSoftware.common.restart'),
        onConfirm: exec,
      })
      return
    }
    void exec()
  }

  const handleSaveSettings = () => {
    const body =
      engine === 'redis'
        ? {
            port: Number(redisPort),
            maxmemoryMb: Number(redisMaxMem),
            maxclients: Number(redisMaxClients),
            maxmemoryPolicy: redisPolicy,
            persistence: redisPersistence,
            remoteAccess: redisRemote,
          }
        : engine === 'mongodb'
          ? { port: Number(mongoPort), bindIp: mongoBindIp.trim() }
          : engine === 'mysql'
            ? {
                port: Number(mysqlPort),
                bindAddress: mysqlBind.trim(),
                skipNetworking: mysqlSkipNet,
              }
            : {
                port: Number(pgPort),
                maxConnections: Number(pgMaxConn),
                sharedBuffers: pgSharedBuffers.trim(),
                workMem: pgWorkMem.trim(),
                maintenanceWorkMem: pgMaintWorkMem.trim(),
                effectiveCacheSize: pgEffCache.trim(),
                logMinDurationMs: Number(pgLogMinDuration),
              }

    setConfirmState({
      title: translate(locale, 'xwhmSoftware.dbServicePanel.saveSettingsRestartRequired'),
      targetLabel: data?.service?.unit ?? engine,
      reversible: true,
      description: translate(locale, 'xwhmSoftware.dbServicePanel.serviceMayRestartClientsLose'),
      confirmLabel: translate(locale, 'xwhmSoftware.common.saveSettings'),
      onConfirm: () =>
        runAction(
          async () => {
            const res = await apiPost(`${base}/settings`, body)
            settingsForm.markSaved()
            return res
          },
          translate(locale, 'xwhmSoftware.dbServicePanel.serviceSettingsSavedVerified'),
        ),
    })
  }

  const loadConfigFile = async (kind: 'config' | 'hba') => {
    setBusy(true)
    setError(null)
    try {
      const res = await apiGet<{ revision: string; text: string; path: string }>(`${base}/${kind}`)
      if (kind === 'config') {
        setFileRevision(res.revision)
        setFileText(res.text)
        setFilePath(res.path)
      } else {
        setHbaRevision(res.revision)
        setHbaText(res.text)
        setHbaPath(res.path)
      }
      pushToast({
        title: translate(locale, 'xwhmSoftware.dbServicePanel.loadedPath', { path: res.path }),
        tone: 'info',
      })
    } catch (err) {
      setError(parseActionFailure(err, locale, translate(locale, 'xwhmSoftware.dbServicePanel.loadFile')))
    } finally {
      setBusy(false)
    }
  }

  const saveConfigFile = (kind: 'config' | 'hba') => {
    const revision = kind === 'config' ? fileRevision : hbaRevision
    const text = kind === 'config' ? fileText : hbaText
    if (!revision) {
      pushToast({
        title: translate(locale, 'xwhmSoftware.dbServicePanel.loadFileBeforeSaving'),
        tone: 'warn',
      })
      return
    }
    setConfirmState({
      title: translate(locale, 'xwhmSoftware.dbServicePanel.saveConfigurationFile'),
      targetLabel: data?.service?.unit ?? engine,
      reversible: true,
      description: translate(locale, 'xwhmSoftware.dbServicePanel.fileReplacesCurrentOneService'),
      confirmLabel: translate(locale, 'xwhmSoftware.dbServicePanel.saveFile'),
      onConfirm: () =>
        runAction(async () => {
          await apiPost(`${base}/${kind}`, { text, expectedRevision: revision })
          if (kind === 'config') setFileRevision('')
          else setHbaRevision('')
        }, translate(locale, 'xwhmSoftware.dbServicePanel.configurationFileSaved')),
    })
  }

  const loadLogs = async () => {
    setBusy(true)
    setError(null)
    try {
      const res = await apiGet<{ path: string; lines: readonly string[] }>(`${base}/log`)
      setLogLines(res.lines)
      setLogPath(res.path)
    } catch (err) {
      setError(parseActionFailure(err, locale, translate(locale, 'xwhmSoftware.dbServicePanel.readLog')))
    } finally {
      setBusy(false)
    }
  }

  const fetchRedisKeys = async (fromCursor: string) => {
    setBusy(true)
    setError(null)
    try {
      const res = await apiPost<{ cursor: string; keys: readonly RedisKeyRow[] }>(`${base}/keys`, {
        db: Number(redisDb),
        cursor: fromCursor,
        match: redisMatch.trim(),
      })
      setRedisKeys(prev => (fromCursor === '0' ? res.keys : [...prev, ...res.keys]))
      setRedisCursor(res.cursor)
    } catch (err) {
      setError(parseActionFailure(err, locale, translate(locale, 'xwhmSoftware.dbServicePanel.scanKeys')))
    } finally {
      setBusy(false)
    }
  }

  const handleMongoUpload = async () => {
    if (!importFile) return
    setBusy(true)
    setError(null)
    setUploadPercent(0)
    try {
      const started = await apiPost<{ id: string; chunkBytes: number }>(`${base}/import`, {
        filename: importFile.name,
        bytes: importFile.size,
      })
      const chunkSize = started.chunkBytes || 524288
      for (let offset = 0; offset < importFile.size; offset += chunkSize) {
        const bytes = new Uint8Array(await importFile.slice(offset, offset + chunkSize).arrayBuffer())
        let binary = ''
        for (let i = 0; i < bytes.length; i += 16384) {
          binary += String.fromCharCode(...bytes.subarray(i, i + 16384))
        }
        setUploadPercent(Math.min(99, Math.round((offset / importFile.size) * 100)))
        await apiPut(`${base}/import/${encodeURIComponent(started.id)}`, {
          offset,
          data: btoa(binary),
        })
      }
      setUploadPercent(100)
      setImportFile(null)
      pushToast({
        title: translate(locale, 'xwhmSoftware.dbServicePanel.archiveUploadedRestoreBackupsList'),
        tone: 'ok',
      })
      await load()
    } catch (err) {
      setError(parseActionFailure(err, locale, translate(locale, 'xwhmSoftware.dbServicePanel.uploadArchive')))
    } finally {
      setBusy(false)
      setUploadPercent(null)
    }
  }

  const installed = data?.installed !== false
  const controllable = data?.actions?.control === true
  const manageable = data?.actions?.manage === true
  const configurable = data?.actions?.settings === true
  const locked = busy || !installed || !manageable
  const settingsLocked = busy || !installed || !configurable
  const serviceFacts = useMemo<FactEntry[]>(() => {
    const items: FactEntry[] = [
      {
        id: 'state',
        label: translate(locale, 'xwhmSoftware.dbServicePanel.serviceState'),
        value: (
          <ServiceStateBadge
            state={data?.service?.active ?? (data?.installed === false ? 'not-installed' : 'unavailable')}
            locale={locale}
          />
        ),
      },
      {
        id: 'boot',
        label: translate(locale, 'xwhmSoftware.dbServicePanel.startsBoot'),
        value: data?.service?.enabled ?? '—',
        technical: Boolean(data?.service?.enabled),
      },
      {
        id: 'version',
        label: translate(locale, 'xwhmSoftware.common.version'),
        value: data?.runtime?.version ?? data?.version ?? '—',
        technical: Boolean(data?.runtime?.version ?? data?.version),
      },
      {
        id: 'data',
        label: translate(locale, 'xwhmSoftware.dbServicePanel.dataDirectory'),
        value: String(data?.files?.data ?? data?.config?.facts?.dbPath ?? '—'),
        technical: true,
      },
    ]

    if (engine === 'redis') {
      items.push(
        {
          id: 'mem',
          label: translate(locale, 'xwhmSoftware.dbServicePanel.usedMemory'),
          value: data?.runtime?.usedMemory !== undefined ? formatBytes(data.runtime.usedMemory, locale) : '—',
          technical: true,
        },
        {
          id: 'clients',
          label: translate(locale, 'xwhmSoftware.dbServicePanel.connectedClients'),
          value: data?.runtime?.connectedClients !== undefined ? formatNumber(data.runtime.connectedClients, locale) : '—',
          technical: true,
        },
        {
          id: 'password',
          label: translate(locale, 'xwhmSoftware.common.password'),
          value: data?.passwordConfigured === true
            ? translate(locale, 'xwhmSoftware.dbServicePanel.set')
            : data?.passwordConfigured === false
              ? translate(locale, 'xwhmSoftware.dbServicePanel.notSet')
              : '—',
        },
      )
    } else if (engine === 'mongodb') {
      items.push(
        {
          id: 'auth',
          label: translate(locale, 'xwhmSoftware.dbServicePanel.accessControl'),
          value: data?.config?.facts?.authorization === 'enabled'
            ? translate(locale, 'xwhmSoftware.common.enabled')
            : data?.installed
              ? translate(locale, 'xwhmSoftware.dbServicePanel.disabled')
              : '—',
        },
        {
          id: 'admin',
          label: translate(locale, 'xwhmSoftware.common.adminUser'),
          value: data?.admin === 'present'
            ? translate(locale, 'xwhmSoftware.dbServicePanel.managedXpanel')
            : data?.admin === 'absent'
              ? translate(locale, 'xwhmSoftware.dbServicePanel.notCreated')
              : '—',
        },
      )
    } else if (engine === 'mysql') {
      const listen = data?.listenCheck
      items.push({
        id: 'listen',
        label: translate(locale, 'xwhmSoftware.dbServicePanel.listenEndpoint'),
        value: listen?.skipNetworking
          ? translate(locale, 'xwhmSoftware.dbServicePanel.localSocketOnly')
          : listen?.bindAddress || listen?.port
            ? `${listen.bindAddress ?? '127.0.0.1'}:${listen.port ?? 3306}`
            : '—',
        technical: !listen?.skipNetworking,
      })
    }

    return items
  }, [data, engine, locale])

  const backupColumns = useMemo<DataTableColumn<DbServiceBackupRow>[]>(() => [
    {
      id: 'name',
      header: translate(locale, 'xwhmSoftware.dbServicePanel.backupArchive'),
      cell: row => <Tech>{row.name}</Tech>,
      sortValue: row => row.name,
      mobileRole: 'primary',
    },
    {
      id: 'size',
      header: translate(locale, 'xwhmSoftware.common.size'),
      numeric: true,
      cell: row => <Bdi className="tabular-nums">{formatBytes(row.sizeBytes, locale)}</Bdi>,
      sortValue: row => row.sizeBytes,
      mobileRole: 'metric',
    },
    {
      id: 'modified',
      header: translate(locale, 'xwhmSoftware.dbServicePanel.created'),
      cell: row => <TimestampCell value={row.modifiedAt} locale={locale} />,
      sortValue: row => row.modifiedAt,
      mobileRole: 'secondary',
    },
    {
      id: 'actions',
      header: translate(locale, 'xwhmSoftware.common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <div className="flex flex-wrap justify-end gap-2">
          <Button
            size="sm"
            variant="secondary"
            disabled={locked}
            onClick={() =>
              setConfirmState({
                title: translate(locale, 'xwhmSoftware.dbServicePanel.restoreBackup'),
                reversible: false,
                description: translate(locale, 'xwhmSoftware.dbServicePanel.backupReplacesCurrentDatabaseContents'),
                targetLabel: row.name,
                destructive: true,
                confirmLabel: translate(locale, 'xwhmSoftware.dbServicePanel.restore'),
                onConfirm: () =>
                  runAction(
                    () => apiPost(`${base}/restore`, { name: row.name }),
                    translate(locale, 'xwhmSoftware.dbServicePanel.backupRestored'),
                  ),
              })
            }
          >
            {translate(locale, 'xwhmSoftware.dbServicePanel.restore')}
          </Button>
          <Button
            size="sm"
            variant="ghost"
            disabled={locked}
            onClick={() =>
              setConfirmState({
                title: translate(locale, 'xwhmSoftware.dbServicePanel.deleteBackup'),
                reversible: false,
                description: translate(locale, 'xwhmSoftware.dbServicePanel.backupFileDeletedCannotUndone'),
                targetLabel: row.name,
                destructive: true,
                confirmLabel: translate(locale, 'common.delete'),
                onConfirm: () =>
                  runAction(
                    () => apiPost(`${base}/backup-delete`, { name: row.name }),
                    translate(locale, 'xwhmSoftware.dbServicePanel.backupDeleted'),
                  ),
              })
            }
          >
            <Trash2 className="size-4" aria-hidden="true" />
          </Button>
        </div>
      ),
    },
  ], [base, busy, installed, locale, runAction])

  const mongoDbColumns = useMemo<DataTableColumn<MongoDbRow>[]>(() => [
    {
      id: 'name',
      header: translate(locale, 'xwhmSoftware.common.database'),
      cell: row => <Tech>{row.name}</Tech>,
      sortValue: row => row.name,
      mobileRole: 'primary',
    },
    {
      id: 'size',
      header: translate(locale, 'xwhmSoftware.common.size'),
      numeric: true,
      cell: row => <Bdi className="tabular-nums">{formatBytes(row.sizeBytes, locale)}</Bdi>,
      sortValue: row => row.sizeBytes,
      mobileRole: 'metric',
    },
    {
      id: 'users',
      header: translate(locale, 'xwhmSoftware.common.users'),
      cell: row => (row.users?.length ? <Tech>{row.users.join(', ')}</Tech> : <span className="text-muted">—</span>),
      mobileRole: 'secondary',
    },
    {
      id: 'actions',
      header: translate(locale, 'xwhmSoftware.common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <div className="flex flex-wrap justify-end gap-2">
          <Button
            size="sm"
            variant="secondary"
            disabled={locked}
            onClick={() =>
              void runAction(
                () => apiPost(`${base}/backup`, { database: row.name }),
                translate(locale, 'xwhmSoftware.dbServicePanel.backupCreated'),
              )
            }
          >
            {translate(locale, 'xwhmSoftware.dbServicePanel.backUp')}
          </Button>
          <Button
            size="sm"
            variant="danger"
            disabled={locked}
            onClick={() =>
              setConfirmState({
                title: translate(locale, 'xwhmSoftware.dbServicePanel.deleteMongodbDatabase'),
                reversible: false,
                description: translate(locale, 'xwhmSoftware.dbServicePanel.databaseDataUsersDeletedCannot'),
                targetLabel: row.name,
                destructive: true,
                confirmLabel: translate(locale, 'common.delete'),
                onConfirm: () =>
                  runAction(
                    () => apiPost(`${base}/database-delete`, { names: [row.name] }),
                    translate(locale, 'xwhmSoftware.dbServicePanel.databaseDeleted'),
                  ),
              })
            }
          >
            {translate(locale, 'common.delete')}
          </Button>
        </div>
      ),
    },
  ], [base, busy, installed, locale, runAction])

  const redisKeyColumns = useMemo<DataTableColumn<RedisKeyRow>[]>(() => [
    {
      id: 'key',
      header: translate(locale, 'xwhmSoftware.dbServicePanel.key'),
      cell: row => (row.key === null ? <span className="text-muted">{translate(locale, 'xwhmSoftware.dbServicePanel.binary')}</span> : <Tech>{row.key}</Tech>),
      mobileRole: 'primary',
    },
    {
      id: 'type',
      header: translate(locale, 'xwhmSoftware.dbServicePanel.type'),
      cell: row => <Tech>{row.type}</Tech>,
      mobileRole: 'secondary',
    },
    {
      id: 'ttl',
      header: translate(locale, 'xwhmSoftware.dbServicePanel.ttl'),
      numeric: true,
      cell: row => (row.ttlSeconds === null ? translate(locale, 'xwhmSoftware.dbServicePanel.noExpiry') : <Bdi className="tabular-nums">{formatDuration(row.ttlSeconds, locale)}</Bdi>),
      mobileRole: 'metric',
    },
    {
      id: 'value',
      header: translate(locale, 'xwhmSoftware.dbServicePanel.valuePreview'),
      cell: row => (
        <Bdi className="font-mono text-[13px] break-all">
          {row.value === null ? '—' : `${row.value}${row.truncated ? '…' : ''}`}
        </Bdi>
      ),
    },
    {
      id: 'actions',
      header: translate(locale, 'xwhmSoftware.common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row =>
        row.key ? (
          <Button
            size="sm"
            variant="danger"
            disabled={locked}
            onClick={() =>
              setConfirmState({
                title: translate(locale, 'xwhmSoftware.dbServicePanel.deleteKey'),
                reversible: false,
                description: translate(locale, 'xwhmSoftware.dbServicePanel.keyValueDeletedCannotUndone'),
                targetLabel: row.key ?? '',
                destructive: true,
                confirmLabel: translate(locale, 'common.delete'),
                onConfirm: () =>
                  runAction(async () => {
                    await apiPost(`${base}/key-delete`, { db: Number(redisDb), key: row.key })
                    await fetchRedisKeys('0')
                  }, translate(locale, 'xwhmSoftware.dbServicePanel.keyDeleted'), false),
              })
            }
          >
            {translate(locale, 'common.delete')}
          </Button>
        ) : null,
    },
  ], [base, busy, locale, redisDb, runAction])

  if (loading && !data) {
    return (
      <Card>
        <div className="space-y-4">
          <Skeleton heightClass="h-6" widthClass="w-48" />
          <Skeleton heightClass="h-24" />
        </div>
      </Card>
    )
  }

  const serviceTitle =
    engine === 'redis'
      ? 'Redis'
      : engine === 'mongodb'
        ? 'MongoDB'
        : engine === 'postgresql'
          ? 'PostgreSQL'
          : 'MariaDB / MySQL'

  const mongoDbRows: readonly MongoDbRow[] = Array.isArray(data?.runtime?.databases)
    ? data.runtime.databases.filter(row => !['admin', 'local', 'config'].includes(row.name))
    : []

  const dbCount = typeof data?.runtime?.databases === 'number' ? Math.min(data.runtime.databases, 64) : 16
  const keyspaceMap = new Map((data?.runtime?.keyspace ?? []).map(k => [k.db, k.keys]))
  const redisDbOptions = Array.from({ length: dbCount }, (_, idx) => ({
    value: String(idx),
    label: translate(locale, 'xwhmSoftware.dbServicePanel.databaseKeys', { idx, keys: keyspaceMap.get(idx) ?? 0 }),
  }))

  const otherVersions = (versions?.available ?? []).filter(v => v !== versions?.current)
  const targetVersion = otherVersions.includes(chosenVersion) ? chosenVersion : (otherVersions[0] ?? '')

  const tabItems = [
    {
      value: 'control',
      label: translate(locale, 'xwhmSoftware.dbServicePanel.serviceSettings'),
      content: (
        <div className="space-y-6">
          <Card>
            <CardHeader
              title={translate(locale, 'xwhmSoftware.dbServicePanel.engineServiceControl', { engine: serviceTitle })}
              actions={
                <Button size="sm" variant="secondary" leadingIcon={<RefreshCw className="size-4" />} onClick={() => void load()} disabled={busy}>
                  {translate(locale, 'common.refresh')}
                </Button>
              }
            />
            <CardBody className="space-y-4">
              {/* Four in a row, except where that leaves one fact alone in the last row. */}
              <FactGrid items={serviceFacts} columns={serviceFacts.length % 4 === 1 ? 3 : 4} />
              {data && !manageable && (
                <p role="note" className="text-sm text-muted">
                  {controllable && configurable
                    ? translate(locale, 'xwhmSoftware.dbServicePanel.xpanelStartsStopsRestartsService')
                    : controllable
                    ? translate(locale, 'xwhmSoftware.dbServicePanel.xpanelStartsStopsRestartsServiceChange')
                    : translate(locale, 'xwhmSoftware.dbServicePanel.xpanelShowsServiceButDoes')}
                </p>
              )}
              <div className="flex flex-wrap gap-2 pt-2">
                <Button size="sm" variant="primary" leadingIcon={<Play className="size-4" />} disabled={busy || !installed || !controllable} onClick={() => handleServiceControl('start')}>
                  {translate(locale, 'xwhmSoftware.common.start')}
                </Button>
                <Button size="sm" variant="secondary" leadingIcon={<RotateCw className="size-4" />} disabled={busy || !installed || !controllable} onClick={() => handleServiceControl('restart')}>
                  {translate(locale, 'xwhmSoftware.common.restart')}
                </Button>
                <Button size="sm" variant="danger" leadingIcon={<Square className="size-4" />} disabled={busy || !installed || !controllable} onClick={() => handleServiceControl('stop')}>
                  {translate(locale, 'xwhmSoftware.common.stop')}
                </Button>
                <Button size="sm" variant="secondary" disabled={busy || !installed || !controllable} onClick={() => handleServiceControl('enable')}>
                  {translate(locale, 'xwhmSoftware.dbServicePanel.startBoot')}
                </Button>
                <Button size="sm" variant="ghost" disabled={busy || !installed || !controllable} onClick={() => handleServiceControl('disable')}>
                  {translate(locale, 'xwhmSoftware.dbServicePanel.disableBootStart')}
                </Button>
              </div>
            </CardBody>
          </Card>

          <Card>
            <CardHeader title={translate(locale, 'xwhmSoftware.dbServicePanel.runtimeSettings')} />
            <CardBody className="space-y-4">
              <LiveFormNotice form={settingsForm} />
              {engine === 'redis' && (
                <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4">
                  <Field label={translate(locale, 'xwhmSoftware.common.port')}>
                    {({ id }) => <Input id={id} type="number" technicalLtr value={redisPort} onChange={e => setRedisPort(e.target.value)} disabled={settingsLocked} />}
                  </Field>
                  <Field label={translate(locale, 'xwhmSoftware.dbServicePanel.maxMemoryMib0Unlimited')}>
                    {({ id }) => <Input id={id} type="number" technicalLtr value={redisMaxMem} onChange={e => setRedisMaxMem(e.target.value)} disabled={settingsLocked} />}
                  </Field>
                  <Field label={translate(locale, 'xwhmSoftware.dbServicePanel.maxClients')}>
                    {({ id }) => <Input id={id} type="number" technicalLtr value={redisMaxClients} onChange={e => setRedisMaxClients(e.target.value)} disabled={settingsLocked} />}
                  </Field>
                  <Field label={translate(locale, 'xwhmSoftware.dbServicePanel.evictionPolicy')}>
                    {({ id }) => (
                      <Select
                        id={id}
                        value={redisPolicy}
                        onValueChange={setRedisPolicy}
                        disabled={settingsLocked}
                        options={[
                          { value: 'noeviction', label: 'noeviction' },
                          { value: 'allkeys-lru', label: 'allkeys-lru' },
                          { value: 'volatile-lru', label: 'volatile-lru' },
                          { value: 'allkeys-lfu', label: 'allkeys-lfu' },
                          { value: 'volatile-ttl', label: 'volatile-ttl' },
                        ]}
                      />
                    )}
                  </Field>
                  <Field label={translate(locale, 'xwhmSoftware.dbServicePanel.persistenceMode')}>
                    {({ id }) => (
                      <Select
                        id={id}
                        value={redisPersistence}
                        onValueChange={setRedisPersistence}
                        disabled={settingsLocked}
                        options={[
                          { value: 'rdb', label: translate(locale, 'xwhmSoftware.dbServicePanel.snapshotsRdb') },
                          { value: 'aof', label: translate(locale, 'xwhmSoftware.dbServicePanel.appendonlyFileAof') },
                          { value: 'none', label: translate(locale, 'xwhmSoftware.dbServicePanel.memoryOnlyNone') },
                        ]}
                      />
                    )}
                  </Field>
                  <div className="flex items-end">
                    <Switch
                      checked={redisRemote}
                      onCheckedChange={setRedisRemote}
                      disabled={settingsLocked}
                      label={translate(locale, 'xwhmSoftware.dbServicePanel.allowRemoteAccess')}
                    />
                  </div>
                </div>
              )}

              {engine === 'mongodb' && (
                <div className="space-y-4">
                  <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                    <Field label={translate(locale, 'xwhmSoftware.common.port')}>
                      {({ id }) => <Input id={id} type="number" technicalLtr value={mongoPort} onChange={e => setMongoPort(e.target.value)} disabled={settingsLocked} />}
                    </Field>
                    <Field label={translate(locale, 'xwhmSoftware.dbServicePanel.bindIpAddresses')}>
                      {({ id }) => <Input id={id} technicalLtr value={mongoBindIp} onChange={e => setMongoBindIp(e.target.value)} disabled={settingsLocked} />}
                    </Field>
                  </div>
                  <div className="flex flex-wrap gap-2">
                    <Button
                      size="sm"
                      variant="secondary"
                      disabled={locked}
                      onClick={() =>
                        setConfirmState({
                          title: translate(locale, 'xwhmSoftware.dbServicePanel.enableMongodbAccessControl'),
                          targetLabel: data?.service?.unit ?? engine,
                          reversible: true,
                          description: translate(locale, 'xwhmSoftware.dbServicePanel.mongodbRestartsProgramsWithoutUser'),
                          confirmLabel: translate(locale, 'xwhmSoftware.dbServicePanel.enable'),
                          onConfirm: () => runAction(() => apiPost(`${base}/auth`, { enabled: true }), translate(locale, 'xwhmSoftware.dbServicePanel.accessControlEnabled')),
                        })
                      }
                    >
                      {translate(locale, 'xwhmSoftware.dbServicePanel.enableAccessControl')}
                    </Button>
                    <Button
                      size="sm"
                      variant="ghost"
                      disabled={locked}
                      onClick={() =>
                        setConfirmState({
                          title: translate(locale, 'xwhmSoftware.dbServicePanel.disableMongodbAccessControl'),
                          targetLabel: data?.service?.unit ?? engine,
                          reversible: true,
                          description: translate(locale, 'xwhmSoftware.dbServicePanel.mongodbRestartsAnyProgramServer'),
                          destructive: true,
                          confirmLabel: translate(locale, 'xwhmSoftware.dbServicePanel.disable'),
                          onConfirm: () => runAction(() => apiPost(`${base}/auth`, { enabled: false }), translate(locale, 'xwhmSoftware.dbServicePanel.accessControlDisabled')),
                        })
                      }
                    >
                      {translate(locale, 'xwhmSoftware.dbServicePanel.disableAccessControl')}
                    </Button>
                  </div>
                </div>
              )}

              {engine === 'mysql' && (
                <div className="space-y-4">
                  <div className="grid grid-cols-1 sm:grid-cols-3 gap-4">
                    <Field label={translate(locale, 'xwhmSoftware.common.port')}>
                      {({ id }) => <Input id={id} type="number" technicalLtr value={mysqlPort} onChange={e => setMysqlPort(e.target.value)} disabled={settingsLocked} />}
                    </Field>
                    <Field label={translate(locale, 'xwhmSoftware.common.bindAddress')}>
                      {({ id }) => <Input id={id} technicalLtr value={mysqlBind} onChange={e => setMysqlBind(e.target.value)} disabled={settingsLocked} />}
                    </Field>
                    <Field
                      label={translate(locale, 'xwhmSoftware.dbServicePanel.maximumConnections')}
                      hint={translate(locale, 'xwhmSoftware.dbServicePanel.setDatabaseTuningPage')}
                    >
                      {({ id }) => <Input id={id} type="number" technicalLtr value={mysqlMaxConn} readOnly />}
                    </Field>
                  </div>
                  <Switch
                    checked={mysqlSkipNet}
                    onCheckedChange={setMysqlSkipNet}
                    disabled={settingsLocked}
                    label={translate(locale, 'xwhmSoftware.dbServicePanel.disableTcpIpNetworkingSkip')}
                  />
                  {mysqlPreviewDiff ? (
                    <CodeBlock title={translate(locale, 'xwhmSoftware.common.dropinPreview')} language="Diff" code={mysqlPreviewDiff} copyable={false} />
                  ) : mysqlPreviewDiff === '' ? (
                    <p role="status" className="text-[13px] text-text-2">{translate(locale, 'xwhmSoftware.dbServicePanel.noChangesPreview')}</p>
                  ) : null}
                </div>
              )}

              {engine === 'postgresql' && (
                <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4">
                  <Field label={translate(locale, 'xwhmSoftware.common.port')}>
                    {({ id }) => <Input id={id} type="number" technicalLtr value={pgPort} onChange={e => setPgPort(e.target.value)} disabled={settingsLocked} />}
                  </Field>
                  <Field label={translate(locale, 'xwhmSoftware.dbServicePanel.maximumConnections')}>
                    {({ id }) => <Input id={id} type="number" technicalLtr value={pgMaxConn} onChange={e => setPgMaxConn(e.target.value)} disabled={settingsLocked} />}
                  </Field>
                  <Field label="shared_buffers">
                    {({ id }) => <Input id={id} technicalLtr value={pgSharedBuffers} onChange={e => setPgSharedBuffers(e.target.value)} disabled={settingsLocked} />}
                  </Field>
                  <Field label="work_mem">
                    {({ id }) => <Input id={id} technicalLtr value={pgWorkMem} onChange={e => setPgWorkMem(e.target.value)} disabled={settingsLocked} />}
                  </Field>
                  <Field label="maintenance_work_mem">
                    {({ id }) => <Input id={id} technicalLtr value={pgMaintWorkMem} onChange={e => setPgMaintWorkMem(e.target.value)} disabled={settingsLocked} />}
                  </Field>
                  <Field label="effective_cache_size">
                    {({ id }) => <Input id={id} technicalLtr value={pgEffCache} onChange={e => setPgEffCache(e.target.value)} disabled={settingsLocked} />}
                  </Field>
                  <Field label="log_min_duration_statement (ms)">
                    {({ id }) => <Input id={id} type="number" technicalLtr value={pgLogMinDuration} onChange={e => setPgLogMinDuration(e.target.value)} disabled={settingsLocked} />}
                  </Field>
                </div>
              )}

              <div className="flex flex-wrap gap-2 pt-2">
                {engine === 'mysql' && (
                  <Button
                    size="sm"
                    variant="secondary"
                    disabled={settingsLocked}
                    onClick={async () => {
                      setBusy(true)
                      setError(null)
                      try {
                        const reply = await apiPost<{ diff?: string; proposedText?: string; changed?: boolean }>(`${base}/preview`, {
                          port: Number(mysqlPort),
                          bindAddress: mysqlBind.trim(),
                          skipNetworking: mysqlSkipNet,
                        })
                        setMysqlPreviewDiff(reply.diff ?? reply.proposedText ?? '')
                      } catch (err) {
                        setError(parseActionFailure(err, locale, translate(locale, 'xwhmSoftware.common.previewDropin')))
                      } finally {
                        setBusy(false)
                      }
                    }}
                  >
                    {translate(locale, 'xwhmSoftware.common.previewDropin')}
                  </Button>
                )}
                <Button size="sm" variant="primary" disabled={settingsLocked} onClick={handleSaveSettings}>
                  {translate(locale, 'xwhmSoftware.common.saveSettings')}
                </Button>
              </div>
            </CardBody>
          </Card>

          {(engine === 'redis' || engine === 'postgresql') && (
            <Columns split={engine === 'redis' ? '7:5' : '5:7'}>
              {engine === 'redis' && (
                <Card>
                  <CardHeader title={translate(locale, 'xwhmSoftware.dbServicePanel.redisAuthentication')} />
                  <CardBody className="space-y-4">
                    <div className="flex flex-wrap items-end gap-4">
                      <Field label={translate(locale, 'xwhmSoftware.common.newPassword')} className="grow basis-60">
                        {({ id }) => (
                          <Input
                            id={id}
                            type="password"
                            allowPasswordToggle
                            technicalLtr
                            value={redisPassword}
                            onChange={e => setRedisPassword(e.target.value)}
                            disabled={locked}
                            autoComplete="new-password"
                            onGenerate={setRedisPassword}
                          />
                        )}
                      </Field>
                      <Button
                        size="sm"
                        variant="primary"
                        disabled={locked || redisPassword.length < 12}
                        onClick={() =>
                          void runAction(async () => {
                            await apiPost(`${base}/password`, { password: redisPassword })
                            setRedisPassword('')
                          }, translate(locale, 'xwhmSoftware.dbServicePanel.redisPasswordUpdated'))
                        }
                      >
                        {translate(locale, 'xwhmSoftware.dbServicePanel.setPassword')}
                      </Button>
                      <Button
                        size="sm"
                        variant="danger"
                        disabled={locked || data?.passwordConfigured === false}
                        onClick={() =>
                          setConfirmState({
                            title: translate(locale, 'xwhmSoftware.dbServicePanel.removeRedisPassword'),
                            targetLabel: data?.service?.unit ?? engine,
                            reversible: true,
                            description: translate(locale, 'xwhmSoftware.dbServicePanel.anyProgramServerConnectWithout'),
                            destructive: true,
                            confirmLabel: translate(locale, 'xwhmSoftware.dbServicePanel.removePassword'),
                            onConfirm: () =>
                              runAction(
                                () => apiPost(`${base}/password`, { password: null }),
                                translate(locale, 'xwhmSoftware.dbServicePanel.redisPasswordRemoved'),
                              ),
                          })
                        }
                      >
                        {translate(locale, 'xwhmSoftware.dbServicePanel.clearPassword')}
                      </Button>
                    </div>
                  </CardBody>
                </Card>
              )}
              {otherVersions.length > 0 && (
                <Card>
                  <CardHeader title={translate(locale, 'xwhmSoftware.dbServicePanel.switchVersion')} />
                  <CardBody className="flex flex-wrap items-end gap-4">
                    <Field label={translate(locale, 'xwhmSoftware.dbServicePanel.targetVersion')} className="w-48">
                      {({ id }) => (
                        <Select
                          id={id}
                          value={targetVersion}
                          onValueChange={setTargetVersion}
                          disabled={busy}
                          options={otherVersions.map(v => ({ value: v, label: v }))}
                        />
                      )}
                    </Field>
                    <Button
                      size="sm"
                      variant="primary"
                      disabled={locked || !targetVersion}
                      onClick={() =>
                        setConfirmState({
                          title: translate(locale, 'xwhmSoftware.dbServicePanel.switchVersionTitle', { version: targetVersion }),
                          reversible: false,
                          description: translate(locale, 'xwhmSoftware.dbServicePanel.backupRunsFirstServiceStops'),
                          targetLabel: targetVersion,
                          confirmLabel: translate(locale, 'xwhmSoftware.dbServicePanel.switchVersion'),
                          onConfirm: () =>
                            runAction(
                              () =>
                                apiPost(
                                  `${base}/version`,
                                  engine === 'redis'
                                    ? { version: targetVersion }
                                    : { major: Number(targetVersion) },
                                ),
                              translate(locale, 'xwhmSoftware.dbServicePanel.versionSwitchSubmitted'),
                            ),
                        })
                      }
                    >
                      {translate(locale, 'xwhmSoftware.dbServicePanel.switchVersion')}
                    </Button>
                  </CardBody>
                </Card>
              )}
              {engine === 'postgresql' && (
                <Card>
                  <CardHeader title={translate(locale, 'xwhmSoftware.dbServicePanel.moveDataDirectory')} />
                  <CardBody className="flex flex-wrap items-end gap-4">
                    <div className="min-w-0 grow basis-60">
                      <FolderPathField
                        label={translate(locale, 'xwhmSoftware.dbServicePanel.newDataDirectoryPath')}
                        value={pgDataTarget}
                        onChange={setPgDataTarget}
                        expect="new"
                        server
                        placeholder="/srv/postgresql"
                        disabled={locked}
                      />
                    </div>
                    <Button
                      size="sm"
                      variant="primary"
                      disabled={locked || !pgDataTarget.trim()}
                      onClick={() =>
                        setConfirmState({
                          title: translate(locale, 'xwhmSoftware.dbServicePanel.movePostgresqlDataDirectory'),
                          reversible: false,
                          description: translate(locale, 'xwhmSoftware.dbServicePanel.postgresqlStopsUntilCopyFinishes'),
                          targetLabel: pgDataTarget.trim(),
                          destructive: true,
                          confirmLabel: translate(locale, 'xwhmSoftware.dbServicePanel.moveDataDirectoryConfirmlabel'),
                          onConfirm: () =>
                            runAction(
                              () => apiPost(`${base}/data-directory`, { target: pgDataTarget.trim() }),
                              translate(locale, 'xwhmSoftware.dbServicePanel.dataDirectoryMoveSubmitted'),
                            ),
                        })
                      }
                    >
                      {translate(locale, 'xwhmSoftware.dbServicePanel.moveDirectory')}
                    </Button>
                  </CardBody>
                </Card>
              )}
            </Columns>
          )}
        </div>
      ),
    },
  ]

  if (engine === 'redis') {
    tabItems.push({
      value: 'keys',
      label: translate(locale, 'xwhmSoftware.dbServicePanel.keyExplorer'),
      content: (
        <div className="space-y-6">
          <Card>
            <CardHeader title={translate(locale, 'xwhmSoftware.dbServicePanel.setUpdateKey')} />
            <CardBody className="space-y-4">
              <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4">
                <Field label={translate(locale, 'xwhmSoftware.common.database')}>
                  {({ id }) => <Select id={id} value={redisDb} onValueChange={setRedisDb} options={redisDbOptions} />}
                </Field>
                <Field label={translate(locale, 'xwhmSoftware.dbServicePanel.keyName')}>
                  {({ id }) => <Input id={id} technicalLtr value={keyName} onChange={e => setKeyName(e.target.value)} disabled={locked} />}
                </Field>
                <Field label={translate(locale, 'xwhmSoftware.dbServicePanel.value')}>
                  {({ id }) => <Input id={id} technicalLtr value={keyValue} onChange={e => setKeyValue(e.target.value)} disabled={locked} />}
                </Field>
                <Field label={translate(locale, 'xwhmSoftware.dbServicePanel.ttlSecondsOptional')}>
                  {({ id }) => <Input id={id} type="number" technicalLtr value={keyTtl} onChange={e => setKeyTtl(e.target.value)} disabled={locked} />}
                </Field>
              </div>
              <div className="flex flex-wrap gap-2">
                <Button
                  size="sm"
                  variant="primary"
                  disabled={locked || !keyName.trim()}
                  onClick={() =>
                    void runAction(async () => {
                      await apiPost(`${base}/key`, {
                        db: Number(redisDb),
                        key: keyName,
                        value: keyValue,
                        ttlSeconds: keyTtl.trim() ? Number(keyTtl) : null,
                      })
                      setKeyName('')
                      setKeyValue('')
                      setKeyTtl('')
                      await fetchRedisKeys('0')
                    }, translate(locale, 'xwhmSoftware.dbServicePanel.keySaved'), false)
                  }
                >
                  {translate(locale, 'xwhmSoftware.dbServicePanel.saveKey')}
                </Button>
                <div className="flex flex-wrap gap-2 sm:ms-auto">
                  <Button
                    size="sm"
                    variant="danger"
                    disabled={locked}
                    onClick={() =>
                      setConfirmState({
                        title: translate(locale, 'xwhmSoftware.dbServicePanel.flushRedisDatabaseDb', { db: redisDb }),
                        reversible: false,
                        description: translate(locale, 'xwhmSoftware.dbServicePanel.everyKeyDatabaseDeletedCannot'),
                        targetLabel: redisDb,
                        destructive: true,
                        confirmLabel: translate(locale, 'xwhmSoftware.dbServicePanel.flushDb'),
                        onConfirm: () =>
                          runAction(async () => {
                            await apiPost(`${base}/flush`, { db: Number(redisDb) })
                            setRedisKeys([])
                          }, translate(locale, 'xwhmSoftware.dbServicePanel.databaseFlushed')),
                      })
                    }
                  >
                    {translate(locale, 'xwhmSoftware.dbServicePanel.flushSelectedDb')}
                  </Button>
                  <Button
                    size="sm"
                    variant="danger"
                    disabled={locked}
                    onClick={() =>
                      setConfirmState({
                        title: translate(locale, 'xwhmSoftware.dbServicePanel.flushAllRedisDatabases'),
                        reversible: false,
                        description: translate(locale, 'xwhmSoftware.dbServicePanel.everyKeyEveryRedisDatabase'),
                        targetLabel: translate(locale, 'xwhmSoftware.common.allDatabases'),
                        destructive: true,
                        confirmLabel: translate(locale, 'xwhmSoftware.dbServicePanel.flushAll'),
                        onConfirm: () =>
                          runAction(async () => {
                            await apiPost(`${base}/flush`, { db: null })
                            setRedisKeys([])
                          }, translate(locale, 'xwhmSoftware.dbServicePanel.allRedisDatabasesFlushed')),
                      })
                    }
                  >
                    {translate(locale, 'xwhmSoftware.dbServicePanel.flushAllDbs')}
                  </Button>
                </div>
              </div>
            </CardBody>
          </Card>

          <DataTable
            rows={redisKeys}
            columns={redisKeyColumns}
            getRowId={(r, ) => r.key ?? `bin-${r.type}-${r.length ?? 0}`}
            searchable={false}
            emptyTitle={translate(locale, 'xwhmSoftware.dbServicePanel.noKeysLoaded')}
            emptyDescription={translate(locale, 'xwhmSoftware.dbServicePanel.chooseDatabaseScanKeysInspect')}
            toolbarExtra={
              <div className="flex flex-wrap items-center gap-2">
                <Input
                  technicalLtr
                  placeholder={translate(locale, 'xwhmSoftware.dbServicePanel.patternEGSession')}
                  value={redisMatch}
                  onChange={e => setRedisMatch(e.target.value)}
                  className="w-72"
                />
                <Button size="sm" variant="secondary" disabled={locked} onClick={() => void fetchRedisKeys('0')}>
                  {translate(locale, 'xwhmSoftware.dbServicePanel.scanKeys')}
                </Button>
                {redisCursor !== '0' && (
                  <Button size="sm" variant="secondary" disabled={locked} onClick={() => void fetchRedisKeys(redisCursor)}>
                    {translate(locale, 'xwhmSoftware.dbServicePanel.loadMore')}
                  </Button>
                )}
              </div>
            }
          />
        </div>
      ),
    })
  }

  if (engine === 'mongodb') {
    tabItems.push({
      value: 'databases',
      label: translate(locale, 'xwhmSoftware.dbServicePanel.databasesImport'),
      content: (
        <div className="space-y-6">
          <Card>
            <CardHeader title={translate(locale, 'xwhmSoftware.dbServicePanel.createMongodbDatabaseUser')} />
            <CardBody className="space-y-4">
              <div className="grid grid-cols-1 sm:grid-cols-3 gap-4">
                <Field label={translate(locale, 'xwhmSoftware.dbServicePanel.databaseName')}>
                  {({ id }) => <Input id={id} technicalLtr value={newDbName} onChange={e => setNewDbName(e.target.value)} disabled={locked} />}
                </Field>
                <Field label={translate(locale, 'xwhmSoftware.common.username')}>
                  {({ id }) => <Input id={id} technicalLtr value={newDbUser} onChange={e => setNewDbUser(e.target.value)} disabled={locked} />}
                </Field>
                <Field label={translate(locale, 'xwhmSoftware.common.password')}>
                  {({ id }) => <Input id={id} type="password" technicalLtr autoComplete="new-password" value={newDbPass} onChange={e => setNewDbPass(e.target.value)} disabled={locked} onGenerate={setNewDbPass} />}
                </Field>
              </div>
              <Button
                size="sm"
                variant="primary"
                disabled={locked || !newDbName.trim() || !newDbUser.trim() || !newDbPass}
                onClick={() =>
                  void runAction(async () => {
                    await apiPost(`${base}/database`, {
                      name: newDbName.trim(),
                      user: newDbUser.trim(),
                      password: newDbPass,
                      server: 'local',
                    })
                    setNewDbName('')
                    setNewDbUser('')
                    setNewDbPass('')
                  }, translate(locale, 'xwhmSoftware.dbServicePanel.mongodbDatabaseCreated'))
                }
              >
                {translate(locale, 'xwhmSoftware.dbServicePanel.createDatabase')}
              </Button>
            </CardBody>
          </Card>

          <DataTable
            rows={mongoDbRows}
            columns={mongoDbColumns}
            getRowId={r => r.name}
            getRowLabel={r => r.name}
            emptyTitle={translate(locale, 'xwhmSoftware.dbServicePanel.noDatabasesYet')}
            emptyDescription={translate(locale, 'xwhmSoftware.dbServicePanel.createMongodbDatabaseAboveImport')}
          />

          <Card>
            <CardHeader title={translate(locale, 'xwhmSoftware.dbServicePanel.importMongodumpArchiveGz')} />
            <CardBody className="flex flex-wrap items-center gap-4">
              <input
                type="file"
                accept=".gz"
                disabled={locked}
                onChange={e => setImportFile(e.target.files?.[0] ?? null)}
                aria-label={translate(locale, 'xwhmSoftware.dbServicePanel.archiveFile')}
                className="ds-input max-w-md"
              />
              <Button
                size="sm"
                variant="primary"
                leadingIcon={<Upload className="size-4" />}
                disabled={locked || !importFile}
                onClick={() => void handleMongoUpload()}
              >
                {uploadPercent !== null
                  ? translate(locale, 'xwhmSoftware.common.uploadingPct', { pct: uploadPercent })
                  : translate(locale, 'xwhmSoftware.dbServicePanel.uploadArchive')}
              </Button>
            </CardBody>
          </Card>
        </div>
      ),
    })
  }

  if (engine === 'redis' || engine === 'mongodb') {
    tabItems.push({
      value: 'backups',
      label: translate(locale, 'xwhmSoftware.dbServicePanel.backups'),
      content: (
        <DataTable
          rows={data?.backups ?? []}
          columns={backupColumns}
          getRowId={r => r.name}
          getRowLabel={r => r.name}
          emptyTitle={translate(locale, 'xwhmSoftware.dbServicePanel.noBackupsYet')}
          emptyDescription={translate(locale, 'xwhmSoftware.dbServicePanel.createSnapshotEnablePointintimeRestore')}
          toolbarExtra={
            <Button
              size="sm"
              variant="primary"
              disabled={locked}
              onClick={() =>
                void runAction(
                  () => apiPost(`${base}/backup`, engine === 'mongodb' ? { database: null } : {}),
                  translate(locale, 'xwhmSoftware.dbServicePanel.backupJobSubmitted'),
                )
              }
            >
              {translate(locale, 'xwhmSoftware.dbServicePanel.createBackup')}
            </Button>
          }
        />
      ),
    })
  }

  tabItems.push(
    {
      value: 'config',
      label: translate(locale, 'xwhmSoftware.dbServicePanel.configurationFile'),
      content: (
        <div className="space-y-6">
          <Card>
            <CardHeader
              title={filePath ? <Tech>{filePath}</Tech> : translate(locale, 'xwhmSoftware.dbServicePanel.configurationFile')}
              actions={
                <div className="flex gap-2">
                  <Button size="sm" variant="secondary" disabled={busy || !installed} onClick={() => void loadConfigFile('config')}>
                    {translate(locale, 'xwhmSoftware.dbServicePanel.loadFile')}
                  </Button>
                  <Button size="sm" variant="primary" disabled={locked || !fileRevision} onClick={() => saveConfigFile('config')}>
                    {translate(locale, 'xwhmSoftware.dbServicePanel.saveFile')}
                  </Button>
                </div>
              }
            />
            <CardBody>
              <textarea
                dir="ltr"
                rows={12}
                value={fileText}
                onChange={e => setFileText(e.target.value)}
                disabled={locked || !fileRevision}
                aria-label={translate(locale, 'xwhmSoftware.dbServicePanel.configurationFileContents')}
                className="ds-input font-mono text-[13px] leading-[20px] min-h-[240px]"
              />
            </CardBody>
          </Card>

          {engine === 'postgresql' && (
            <Card>
              <CardHeader
                title={hbaPath ? <Tech>{hbaPath}</Tech> : 'pg_hba.conf'}
                actions={
                  <div className="flex gap-2">
                    <Button size="sm" variant="secondary" disabled={busy || !installed} onClick={() => void loadConfigFile('hba')}>
                      {translate(locale, 'xwhmSoftware.dbServicePanel.loadPgHbaConf')}
                    </Button>
                    <Button size="sm" variant="primary" disabled={locked || !hbaRevision} onClick={() => saveConfigFile('hba')}>
                      {translate(locale, 'xwhmSoftware.dbServicePanel.savePgHbaConf')}
                    </Button>
                  </div>
                }
              />
              <CardBody>
                <textarea
                  dir="ltr"
                  rows={10}
                  value={hbaText}
                  onChange={e => setHbaText(e.target.value)}
                  disabled={locked || !hbaRevision}
                  aria-label="pg_hba.conf"
                  className="ds-input font-mono text-[13px] leading-[20px] min-h-[200px]"
                />
              </CardBody>
            </Card>
          )}
        </div>
      ),
    },
    {
      value: 'logs',
      label: translate(locale, 'xwhmSoftware.common.logs'),
      content: (
        <Card>
          <CardHeader
            title={logPath ? <Tech>{logPath}</Tech> : translate(locale, 'xwhmSoftware.dbServicePanel.serviceLog')}
            actions={
              <Button size="sm" variant="secondary" disabled={locked} onClick={() => void loadLogs()}>
                {translate(locale, 'xwhmSoftware.dbServicePanel.readLog')}
              </Button>
            }
          />
          <CardBody>
            {logLines === null ? (
              <EmptyState
                title={translate(locale, 'xwhmSoftware.dbServicePanel.logNotLoaded')}
                description={translate(locale, 'xwhmSoftware.dbServicePanel.clickReadLogFetchLatest')}
              />
            ) : (
              <pre
                dir="ltr"
                tabIndex={0}
                className="max-h-80 overflow-auto rounded-control border border-line bg-code text-code-text p-4 text-[13px] leading-[20px] font-mono whitespace-pre-wrap"
              >
                {logLines.length > 0 ? logLines.join('\n') : translate(locale, 'xwhmSoftware.dbServicePanel.logEmpty')}
              </pre>
            )}
          </CardBody>
        </Card>
      ),
    },
  )

  return (
    <div className="space-y-4">
      <ApiErrorBanner error={error} onRetry={() => void load()} locale={locale} />
      {jobReceipt && (
        <JobReceiptBanner jobId={jobReceipt.id} message={jobReceipt.message} locale={locale} />
      )}
      <Tabs items={tabItems} />

      <ConfirmDialog
        open={confirmState !== null}
        onOpenChange={open => {
          if (!open) setConfirmState(null)
        }}
        title={confirmState?.title ?? ''}
        description={confirmState?.description ?? ''}
        targetLabel={confirmState?.targetLabel ?? ''}
        reversible={confirmState?.reversible ?? false}
        destructive={confirmState?.destructive}
        confirmLabel={confirmState?.confirmLabel}
        onConfirm={async () => {
          if (confirmState) await confirmState.onConfirm()
        }}
      />
    </div>
  )
}
