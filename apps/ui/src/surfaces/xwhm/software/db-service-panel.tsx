import { Play, RefreshCw, RotateCw, Square, Trash2, Upload } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { CodeBlock } from '../../../components/index.ts'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { EmptyState } from '../../../components/EmptyState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveFormNotice } from '../../../components/LiveFormNotice.tsx'
import { Select } from '../../../components/Select.tsx'
import { Skeleton } from '../../../components/Skeleton.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { formatBytes, formatDuration, formatNumber, toAsciiDigits } from '../../../lib/formatters.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import {
  ApiErrorBanner,
  FactGrid,
  JobReceiptBanner,
  parseApiFailure,
  ServiceStateBadge,
  Tech,
  TimestampCell,
  type FactEntry,
  type ParsedApiFailure,
} from './shared.tsx'
import { bi, biTpl } from './shared.tsx'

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
  readonly pendingRestart?: readonly string[]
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
  readonly targetLabel?: string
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

function generateStrongSecret(): string {
  const chars = 'ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789-_!@#%'
  const buf = new Uint32Array(20)
  crypto.getRandomValues(buf)
  return Array.from(buf, v => chars[v % chars.length] ?? 'x').join('')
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
            message: bi(locale, 'Job submitted. Refresh after completion to verify state.', 'تم إرسال المهمة. حدّث الصفحة بعد الانتهاء للتحقق من الحالة.'),
          })
        }
        pushToast({ title: successTitle, tone: 'ok' })
        if (reread) {
          await load()
          onChanged?.()
        }
      } catch (err) {
        setError(parseApiFailure(err, locale))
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
        bi(locale, 'Service state updated.', 'تم تحديث حالة الخدمة.'),
      )
    }
    if (action === 'stop' || action === 'restart') {
      setConfirmState({
        title: action === 'stop' ? bi(locale, 'Stop the database service?', 'إيقاف خدمة قاعدة البيانات؟') : bi(locale, 'Restart the database service?', 'إعادة تشغيل خدمة قاعدة البيانات؟'),
        description:
          action === 'stop'
            ? bi(locale, 'Sites and programs that use it stop working until you start it again.', 'تتوقف المواقع والبرامج التي تستخدمها حتى تشغّلها من جديد.')
            : bi(locale, 'Connected clients lose their connection for a moment while it restarts.', 'يفقد العملاء المتصلون اتصالهم للحظات أثناء إعادة التشغيل.'),
        destructive: action === 'stop',
        confirmLabel: action === 'stop' ? bi(locale, 'Stop', 'إيقاف') : bi(locale, 'Restart', 'إعادة تشغيل'),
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
      title: bi(locale, 'Save settings and restart if required?', 'حفظ الإعدادات وإعادة التشغيل عند الحاجة؟'),
      description: bi(
        locale,
        'The service may restart, and clients then lose their connection for a moment. The previous settings return by themselves if it does not answer.',
        'قد يُعاد تشغيل الخدمة فيفقد العملاء اتصالهم للحظات. تعود الإعدادات السابقة تلقائيًا إذا لم تستجب.',
      ),
      confirmLabel: bi(locale, 'Save settings', 'حفظ الإعدادات'),
      onConfirm: () =>
        runAction(
          async () => {
            const res = await apiPost(`${base}/settings`, body)
            settingsForm.markSaved()
            return res
          },
          bi(locale, 'Service settings saved and verified.', 'تم حفظ إعدادات الخدمة والتحقق منها.'),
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
        title: biTpl(locale, 'Loaded {path}', 'تم تحميل {path}', { path: res.path }),
        tone: 'info',
      })
    } catch (err) {
      setError(parseApiFailure(err, locale))
    } finally {
      setBusy(false)
    }
  }

  const saveConfigFile = (kind: 'config' | 'hba') => {
    const revision = kind === 'config' ? fileRevision : hbaRevision
    const text = kind === 'config' ? fileText : hbaText
    if (!revision) {
      pushToast({
        title: bi(locale, 'Load the file before saving.', 'قم بتحميل الملف قبل الحفظ.'),
        tone: 'warn',
      })
      return
    }
    setConfirmState({
      title: bi(locale, 'Save configuration file?', 'حفظ ملف الإعدادات؟'),
      description: bi(
        locale,
        'The file replaces the current one and the service may restart. The previous file returns by itself if the service refuses it.',
        'يحل الملف محل الحالي وقد يُعاد تشغيل الخدمة. يعود الملف السابق تلقائيًا إذا رفضته الخدمة.',
      ),
      confirmLabel: bi(locale, 'Save file', 'حفظ الملف'),
      onConfirm: () =>
        runAction(async () => {
          await apiPost(`${base}/${kind}`, { text, expectedRevision: revision })
          if (kind === 'config') setFileRevision('')
          else setHbaRevision('')
        }, bi(locale, 'Configuration file saved.', 'تم حفظ ملف الإعدادات.')),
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
      setError(parseApiFailure(err, locale))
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
      setError(parseApiFailure(err, locale))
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
        title: bi(locale, 'Archive uploaded. Restore it from the backups list.', 'تم رفع الأرشيف. يمكنك استعادته من قائمة النسخ الاحتياطية.'),
        tone: 'ok',
      })
      await load()
    } catch (err) {
      setError(parseApiFailure(err, locale))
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
        label: bi(locale, 'Service state', 'حالة الخدمة'),
        value: (
          <ServiceStateBadge
            state={data?.service?.active ?? (data?.installed === false ? 'not-installed' : 'unavailable')}
            locale={locale}
          />
        ),
      },
      {
        id: 'boot',
        label: bi(locale, 'Starts at boot', 'البدء عند الإقلاع'),
        value: data?.service?.enabled ?? '—',
        technical: Boolean(data?.service?.enabled),
      },
      {
        id: 'version',
        label: bi(locale, 'Version', 'الإصدار'),
        value: data?.runtime?.version ?? data?.version ?? '—',
        technical: Boolean(data?.runtime?.version ?? data?.version),
      },
      {
        id: 'data',
        label: bi(locale, 'Data directory', 'مجلد البيانات'),
        value: String(data?.files?.data ?? data?.config?.facts?.dbPath ?? '—'),
        technical: true,
      },
    ]

    if (engine === 'redis') {
      items.push(
        {
          id: 'mem',
          label: bi(locale, 'Used memory', 'الذاكرة المستخدمة'),
          value: data?.runtime?.usedMemory !== undefined ? formatBytes(data.runtime.usedMemory, locale) : '—',
          technical: true,
        },
        {
          id: 'clients',
          label: bi(locale, 'Connected clients', 'العملاء المتصلون'),
          value: data?.runtime?.connectedClients !== undefined ? formatNumber(data.runtime.connectedClients, locale) : '—',
          technical: true,
        },
        {
          id: 'password',
          label: bi(locale, 'Password', 'كلمة المرور'),
          value: data?.passwordConfigured === true
            ? bi(locale, 'Set', 'مضبوطة')
            : data?.passwordConfigured === false
              ? bi(locale, 'Not set', 'غير مضبوطة')
              : '—',
        },
      )
    } else if (engine === 'mongodb') {
      items.push(
        {
          id: 'auth',
          label: bi(locale, 'Access control', 'التحكم بالوصول'),
          value: data?.config?.facts?.authorization === 'enabled'
            ? bi(locale, 'Enabled', 'مفعل')
            : data?.installed
              ? bi(locale, 'Disabled', 'معطل')
              : '—',
        },
        {
          id: 'admin',
          label: bi(locale, 'Admin user', 'المستخدم الإداري'),
          value: data?.admin === 'present'
            ? bi(locale, 'Managed by xPanel', 'يدار بواسطة xPanel')
            : data?.admin === 'absent'
              ? bi(locale, 'Not created', 'غير منشأ')
              : '—',
        },
      )
    } else if (engine === 'mysql') {
      const listen = data?.listenCheck
      items.push({
        id: 'listen',
        label: bi(locale, 'Listen endpoint', 'نقطة الاستماع'),
        value: listen?.skipNetworking
          ? bi(locale, 'Local socket only', 'مقبس محلي فقط')
          : listen?.bindAddress || listen?.port
            ? `${listen.bindAddress ?? '127.0.0.1'}:${listen.port ?? 3306}`
            : '—',
        technical: !listen?.skipNetworking,
      })
    }

    if (Array.isArray(data?.pendingRestart) && data.pendingRestart.length > 0) {
      items.push({
        id: 'pending',
        label: bi(locale, 'Pending restart', 'بانتظار إعادة التشغيل'),
        value: data.pendingRestart.join(', '),
        technical: true,
      })
    }
    return items
  }, [data, engine, locale])

  const backupColumns = useMemo<DataTableColumn<DbServiceBackupRow>[]>(() => [
    {
      id: 'name',
      header: bi(locale, 'Backup archive', 'أرشيف النسخة الاحتياطية'),
      cell: row => <Tech>{row.name}</Tech>,
      sortValue: row => row.name,
      mobileRole: 'primary',
    },
    {
      id: 'size',
      header: bi(locale, 'Size', 'الحجم'),
      numeric: true,
      cell: row => <Bdi className="tabular-nums">{formatBytes(row.sizeBytes, locale)}</Bdi>,
      sortValue: row => row.sizeBytes,
      mobileRole: 'metric',
    },
    {
      id: 'modified',
      header: bi(locale, 'Created', 'تاريخ الإنشاء'),
      cell: row => <TimestampCell value={row.modifiedAt} locale={locale} />,
      sortValue: row => row.modifiedAt,
      mobileRole: 'secondary',
    },
    {
      id: 'actions',
      header: bi(locale, 'Actions', 'الإجراءات'),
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
                title: bi(locale, 'Restore backup?', 'استعادة النسخة الاحتياطية؟'),
                description: bi(locale, 'The backup replaces the current database contents. This cannot be undone.', 'تحل النسخة محل بيانات القاعدة الحالية، ولا يمكن التراجع.'),
                targetLabel: row.name,
                destructive: true,
                confirmLabel: bi(locale, 'Restore', 'استعادة'),
                onConfirm: () =>
                  runAction(
                    () => apiPost(`${base}/restore`, { name: row.name }),
                    bi(locale, 'Backup restored.', 'تمت استعادة النسخة الاحتياطية.'),
                  ),
              })
            }
          >
            {bi(locale, 'Restore', 'استعادة')}
          </Button>
          <Button
            size="sm"
            variant="ghost"
            disabled={locked}
            onClick={() =>
              setConfirmState({
                title: bi(locale, 'Delete backup?', 'حذف النسخة الاحتياطية؟'),
                description: bi(locale, 'The backup file is deleted. This cannot be undone.', 'يُحذف ملف النسخة، ولا يمكن التراجع.'),
                targetLabel: row.name,
                destructive: true,
                confirmLabel: bi(locale, 'Delete', 'حذف'),
                onConfirm: () =>
                  runAction(
                    () => apiPost(`${base}/backup-delete`, { name: row.name }),
                    bi(locale, 'Backup deleted.', 'تم حذف النسخة الاحتياطية.'),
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
      header: bi(locale, 'Database', 'قاعدة البيانات'),
      cell: row => <Tech>{row.name}</Tech>,
      sortValue: row => row.name,
      mobileRole: 'primary',
    },
    {
      id: 'size',
      header: bi(locale, 'Size', 'الحجم'),
      numeric: true,
      cell: row => <Bdi className="tabular-nums">{formatBytes(row.sizeBytes, locale)}</Bdi>,
      sortValue: row => row.sizeBytes,
      mobileRole: 'metric',
    },
    {
      id: 'users',
      header: bi(locale, 'Users', 'المستخدمون'),
      cell: row => (row.users?.length ? <Tech>{row.users.join(', ')}</Tech> : <span className="text-muted">—</span>),
      mobileRole: 'secondary',
    },
    {
      id: 'actions',
      header: bi(locale, 'Actions', 'الإجراءات'),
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
                bi(locale, 'Backup created.', 'تم إنشاء النسخة الاحتياطية.'),
              )
            }
          >
            {bi(locale, 'Back up', 'نسخ احتياطي')}
          </Button>
          <Button
            size="sm"
            variant="danger"
            disabled={locked}
            onClick={() =>
              setConfirmState({
                title: bi(locale, 'Delete MongoDB database?', 'حذف قاعدة بيانات MongoDB؟'),
                description: bi(locale, 'The database data and its users are deleted. This cannot be undone.', 'تُحذف بيانات القاعدة ومستخدموها، ولا يمكن التراجع.'),
                targetLabel: row.name,
                destructive: true,
                confirmLabel: bi(locale, 'Delete', 'حذف'),
                onConfirm: () =>
                  runAction(
                    () => apiPost(`${base}/database-delete`, { names: [row.name], confirmation: row.name }),
                    bi(locale, 'Database deleted.', 'تم حذف قاعدة البيانات.'),
                  ),
              })
            }
          >
            {bi(locale, 'Delete', 'حذف')}
          </Button>
        </div>
      ),
    },
  ], [base, busy, installed, locale, runAction])

  const redisKeyColumns = useMemo<DataTableColumn<RedisKeyRow>[]>(() => [
    {
      id: 'key',
      header: bi(locale, 'Key', 'المفتاح'),
      cell: row => (row.key === null ? <span className="text-muted">{bi(locale, '(binary)', '(ثنائي)')}</span> : <Tech>{row.key}</Tech>),
      mobileRole: 'primary',
    },
    {
      id: 'type',
      header: bi(locale, 'Type', 'النوع'),
      cell: row => <Tech>{row.type}</Tech>,
      mobileRole: 'secondary',
    },
    {
      id: 'ttl',
      header: bi(locale, 'TTL', 'مدة الصلاحية'),
      numeric: true,
      cell: row => (row.ttlSeconds === null ? bi(locale, 'No expiry', 'بدون انتهاء') : <Bdi className="tabular-nums">{formatDuration(row.ttlSeconds, locale)}</Bdi>),
      mobileRole: 'metric',
    },
    {
      id: 'value',
      header: bi(locale, 'Value preview', 'معاينة القيمة'),
      cell: row => (
        <Bdi className="font-mono text-[13px] break-all">
          {row.value === null ? '—' : `${row.value}${row.truncated ? '…' : ''}`}
        </Bdi>
      ),
    },
    {
      id: 'actions',
      header: bi(locale, 'Actions', 'الإجراءات'),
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
                title: bi(locale, 'Delete key?', 'حذف المفتاح؟'),
                description: bi(locale, 'The key and its value are deleted. This cannot be undone.', 'يُحذف المفتاح وقيمته، ولا يمكن التراجع.'),
                targetLabel: row.key ?? undefined,
                destructive: true,
                confirmLabel: bi(locale, 'Delete', 'حذف'),
                onConfirm: () =>
                  runAction(async () => {
                    await apiPost(`${base}/key-delete`, { db: Number(redisDb), key: row.key })
                    await fetchRedisKeys('0')
                  }, bi(locale, 'Key deleted.', 'تم حذف المفتاح.'), false),
              })
            }
          >
            {bi(locale, 'Delete', 'حذف')}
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
    label: toAsciiDigits(
      locale === 'ar'
        ? `القاعدة ${idx} (${keyspaceMap.get(idx) ?? 0} مفاتيح)`
        : `DB ${idx} (${keyspaceMap.get(idx) ?? 0} keys)`,
    ),
  }))

  const otherVersions = (versions?.available ?? []).filter(v => v !== versions?.current)
  const targetVersion = otherVersions.includes(chosenVersion) ? chosenVersion : (otherVersions[0] ?? '')

  const tabItems = [
    {
      value: 'control',
      label: bi(locale, 'Service & settings', 'الخدمة والإعدادات'),
      content: (
        <div className="space-y-6">
          <Card>
            <CardHeader
              title={biTpl(locale, '{engine} service control', 'التحكم في خدمة {engine}', { engine: serviceTitle })}
              actions={
                <Button size="sm" variant="secondary" leadingIcon={<RefreshCw className="size-4" />} onClick={() => void load()} disabled={busy}>
                  {bi(locale, 'Refresh', 'تحديث')}
                </Button>
              }
            />
            <CardBody className="space-y-4">
              <FactGrid items={serviceFacts} columns={3} />
              {data && !manageable && (
                <p role="note" className="text-sm text-muted">
                  {controllable && configurable
                    ? bi(
                        locale,
                        'xPanel starts, stops and restarts this service and saves its settings form. Change its files, data and version on the server itself.',
                        'يشغّل xPanel هذه الخدمة ويوقفها ويعيد تشغيلها ويحفظ نموذج إعداداتها. غيّر ملفاتها وبياناتها وإصدارها على الخادم نفسه.',
                      )
                    : controllable
                    ? bi(
                        locale,
                        'xPanel starts, stops and restarts this service. Change its settings, files, data and version on the server itself.',
                        'يشغّل xPanel هذه الخدمة ويوقفها ويعيد تشغيلها. غيّر إعداداتها وملفاتها وبياناتها وإصدارها على الخادم نفسه.',
                      )
                    : bi(
                        locale,
                        'xPanel shows this service but does not change it. Manage it on the server itself.',
                        'يعرض xPanel هذه الخدمة ولا يغيّرها. أدِرها على الخادم نفسه.',
                      )}
                </p>
              )}
              <div className="flex flex-wrap gap-2 pt-2">
                <Button size="sm" variant="primary" leadingIcon={<Play className="size-4" />} disabled={busy || !installed || !controllable} onClick={() => handleServiceControl('start')}>
                  {bi(locale, 'Start', 'تشغيل')}
                </Button>
                <Button size="sm" variant="secondary" leadingIcon={<RotateCw className="size-4" />} disabled={busy || !installed || !controllable} onClick={() => handleServiceControl('restart')}>
                  {bi(locale, 'Restart', 'إعادة تشغيل')}
                </Button>
                <Button size="sm" variant="danger" leadingIcon={<Square className="size-4" />} disabled={busy || !installed || !controllable} onClick={() => handleServiceControl('stop')}>
                  {bi(locale, 'Stop', 'إيقاف')}
                </Button>
                <Button size="sm" variant="secondary" disabled={busy || !installed || !controllable} onClick={() => handleServiceControl('enable')}>
                  {bi(locale, 'Start at boot', 'تفعيل عند الإقلاع')}
                </Button>
                <Button size="sm" variant="ghost" disabled={busy || !installed || !controllable} onClick={() => handleServiceControl('disable')}>
                  {bi(locale, 'Disable boot start', 'تعطيل الإقلاع التلقائي')}
                </Button>
              </div>
            </CardBody>
          </Card>

          <Card>
            <CardHeader title={bi(locale, 'Runtime settings', 'إعدادات التشغيل')} />
            <CardBody className="space-y-4">
              <LiveFormNotice form={settingsForm} />
              {engine === 'redis' && (
                <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4">
                  <Field label={bi(locale, 'Port', 'المنفذ')}>
                    {({ id }) => <Input id={id} type="number" technicalLtr value={redisPort} onChange={e => setRedisPort(e.target.value)} disabled={settingsLocked} />}
                  </Field>
                  <Field label={bi(locale, 'Max memory (MiB, 0 = unlimited)', 'الحد الأقصى للذاكرة (MiB، 0 = غير محدود)')}>
                    {({ id }) => <Input id={id} type="number" technicalLtr value={redisMaxMem} onChange={e => setRedisMaxMem(e.target.value)} disabled={settingsLocked} />}
                  </Field>
                  <Field label={bi(locale, 'Max clients', 'أقصى عدد عملاء')}>
                    {({ id }) => <Input id={id} type="number" technicalLtr value={redisMaxClients} onChange={e => setRedisMaxClients(e.target.value)} disabled={settingsLocked} />}
                  </Field>
                  <Field label={bi(locale, 'Eviction policy', 'سياسة الإخلاء')}>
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
                  <Field label={bi(locale, 'Persistence mode', 'نمط الحفظ الدائم')}>
                    {({ id }) => (
                      <Select
                        id={id}
                        value={redisPersistence}
                        onValueChange={setRedisPersistence}
                        disabled={settingsLocked}
                        options={[
                          { value: 'rdb', label: bi(locale, 'Snapshots (RDB)', 'لقطات (RDB)') },
                          { value: 'aof', label: bi(locale, 'Append-only file (AOF)', 'ملف الإلحاق (AOF)') },
                          { value: 'none', label: bi(locale, 'Memory only (None)', 'الذاكرة فقط') },
                        ]}
                      />
                    )}
                  </Field>
                  <div className="flex items-end">
                    <Switch
                      checked={redisRemote}
                      onCheckedChange={setRedisRemote}
                      disabled={settingsLocked}
                      label={bi(locale, 'Allow remote access', 'السماح بالوصول البعيد')}
                    />
                  </div>
                </div>
              )}

              {engine === 'mongodb' && (
                <div className="space-y-4">
                  <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                    <Field label={bi(locale, 'Port', 'المنفذ')}>
                      {({ id }) => <Input id={id} type="number" technicalLtr value={mongoPort} onChange={e => setMongoPort(e.target.value)} disabled={settingsLocked} />}
                    </Field>
                    <Field label={bi(locale, 'Bind IP addresses', 'عناوين IP للاستماع')}>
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
                          title: bi(locale, 'Enable MongoDB access control?', 'تفعيل التحكم بالوصول في MongoDB؟'),
                          description: bi(locale, 'MongoDB restarts, and programs without a user name and password can no longer connect. You can turn it off again.', 'يُعاد تشغيل MongoDB، ولا تتصل به البرامج التي لا تستخدم اسم مستخدم وكلمة مرور. يمكنك تعطيله من جديد.'),
                          confirmLabel: bi(locale, 'Enable', 'تفعيل'),
                          onConfirm: () => runAction(() => apiPost(`${base}/auth`, { enabled: true }), bi(locale, 'Access control enabled.', 'تم تفعيل التحكم بالوصول.')),
                        })
                      }
                    >
                      {bi(locale, 'Enable access control', 'تفعيل التحكم بالوصول')}
                    </Button>
                    <Button
                      size="sm"
                      variant="ghost"
                      disabled={locked}
                      onClick={() =>
                        setConfirmState({
                          title: bi(locale, 'Disable MongoDB access control?', 'تعطيل التحكم بالوصول في MongoDB؟'),
                          description: bi(locale, 'MongoDB restarts, and any program on this server can connect without a password. You can turn it on again.', 'يُعاد تشغيل MongoDB، ويستطيع أي برنامج على هذا الخادم الاتصال بلا كلمة مرور. يمكنك تفعيله من جديد.'),
                          destructive: true,
                          confirmLabel: bi(locale, 'Disable', 'تعطيل'),
                          onConfirm: () => runAction(() => apiPost(`${base}/auth`, { enabled: false }), bi(locale, 'Access control disabled.', 'تم تعطيل التحكم بالوصول.')),
                        })
                      }
                    >
                      {bi(locale, 'Disable access control', 'تعطيل التحكم بالوصول')}
                    </Button>
                  </div>
                </div>
              )}

              {engine === 'mysql' && (
                <div className="space-y-4">
                  <div className="grid grid-cols-1 sm:grid-cols-3 gap-4">
                    <Field label={bi(locale, 'Port', 'المنفذ')}>
                      {({ id }) => <Input id={id} type="number" technicalLtr value={mysqlPort} onChange={e => setMysqlPort(e.target.value)} disabled={settingsLocked} />}
                    </Field>
                    <Field label={bi(locale, 'Bind address', 'عنوان الاستماع')}>
                      {({ id }) => <Input id={id} technicalLtr value={mysqlBind} onChange={e => setMysqlBind(e.target.value)} disabled={settingsLocked} />}
                    </Field>
                    <Field
                      label={bi(locale, 'Maximum connections', 'الحد الأقصى للاتصالات')}
                      hint={bi(locale, 'Set on the Database tuning page.', 'يُضبط من صفحة ضبط قاعدة البيانات.')}
                    >
                      {({ id }) => <Input id={id} type="number" technicalLtr value={mysqlMaxConn} readOnly />}
                    </Field>
                  </div>
                  <Switch
                    checked={mysqlSkipNet}
                    onCheckedChange={setMysqlSkipNet}
                    disabled={settingsLocked}
                    label={bi(locale, 'Disable TCP/IP networking (skip_networking)', 'تعطيل شبكات TCP/IP (skip_networking)')}
                  />
                  {mysqlPreviewDiff ? (
                    <CodeBlock title={bi(locale, 'Drop-in preview', 'معاينة الملف')} language="Diff" code={mysqlPreviewDiff} copyable={false} />
                  ) : mysqlPreviewDiff === '' ? (
                    <p role="status" className="text-[13px] text-text-2">{bi(locale, 'No changes to preview.', 'لا توجد تغييرات للمعاينة.')}</p>
                  ) : null}
                </div>
              )}

              {engine === 'postgresql' && (
                <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4">
                  <Field label={bi(locale, 'Port', 'المنفذ')}>
                    {({ id }) => <Input id={id} type="number" technicalLtr value={pgPort} onChange={e => setPgPort(e.target.value)} disabled={settingsLocked} />}
                  </Field>
                  <Field label={bi(locale, 'Maximum connections', 'الحد الأقصى للاتصالات')}>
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
                        setError(parseApiFailure(err, locale))
                      } finally {
                        setBusy(false)
                      }
                    }}
                  >
                    {bi(locale, 'Preview drop-in', 'معاينة الإعدادات')}
                  </Button>
                )}
                <Button size="sm" variant="primary" disabled={settingsLocked} onClick={handleSaveSettings}>
                  {bi(locale, 'Save settings', 'حفظ الإعدادات')}
                </Button>
              </div>
            </CardBody>
          </Card>

          {engine === 'redis' && (
            <Card>
              <CardHeader title={bi(locale, 'Redis authentication', 'مصادقة Redis')} />
              <CardBody className="space-y-4">
                <div className="flex flex-wrap items-end gap-4">
                  <Field label={bi(locale, 'New password', 'كلمة المرور الجديدة')} className="flex-1 min-w-[240px]">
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
                      />
                    )}
                  </Field>
                  <Button size="sm" variant="secondary" disabled={locked} onClick={() => setRedisPassword(generateStrongSecret())}>
                    {bi(locale, 'Generate', 'توليد')}
                  </Button>
                  <Button
                    size="sm"
                    variant="primary"
                    disabled={locked || redisPassword.length < 12}
                    onClick={() =>
                      void runAction(async () => {
                        await apiPost(`${base}/password`, { password: redisPassword })
                        setRedisPassword('')
                      }, bi(locale, 'Redis password updated.', 'تم تحديث كلمة مرور Redis.'))
                    }
                  >
                    {bi(locale, 'Set password', 'تعيين كلمة المرور')}
                  </Button>
                  <Button
                    size="sm"
                    variant="danger"
                    disabled={locked || data?.passwordConfigured === false}
                    onClick={() =>
                      setConfirmState({
                        title: bi(locale, 'Remove Redis password?', 'إزالة كلمة مرور Redis؟'),
                        description: bi(locale, 'Any program on this server can connect without a password. You can set a password again.', 'يستطيع أي برنامج على هذا الخادم الاتصال بلا كلمة مرور. يمكنك تعيين كلمة مرور من جديد.'),
                        destructive: true,
                        confirmLabel: bi(locale, 'Remove password', 'إزالة كلمة المرور'),
                        onConfirm: () =>
                          runAction(
                            () => apiPost(`${base}/password`, { password: null }),
                            bi(locale, 'Redis password removed.', 'تمت إزالة كلمة مرور Redis.'),
                          ),
                      })
                    }
                  >
                    {bi(locale, 'Clear password', 'مسح كلمة المرور')}
                  </Button>
                </div>
              </CardBody>
            </Card>
          )}

          {(engine === 'redis' || engine === 'postgresql') && otherVersions.length > 0 && (
            <Card>
              <CardHeader title={bi(locale, 'Switch version', 'تبديل الإصدار')} />
              <CardBody className="flex flex-wrap items-end gap-4">
                <Field label={bi(locale, 'Target version', 'الإصدار المستهدف')} className="min-w-[200px]">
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
                      title: biTpl(locale, 'Switch to {version}?', 'التبديل إلى {version}؟', { version: targetVersion }),
                      description: bi(
                        locale,
                        'A backup runs first, then the service stops during the switch. The current version returns by itself only if the switch fails.',
                        'تُنفذ نسخة احتياطية أولًا، ثم تتوقف الخدمة أثناء التبديل. يعود الإصدار الحالي تلقائيًا فقط إذا فشل التبديل.',
                      ),
                      targetLabel: targetVersion,
                      confirmLabel: bi(locale, 'Switch version', 'تبديل الإصدار'),
                      onConfirm: () =>
                        runAction(
                          () =>
                            apiPost(
                              `${base}/version`,
                              engine === 'redis'
                                ? { version: targetVersion }
                                : { major: Number(targetVersion), confirmation: targetVersion },
                            ),
                          bi(locale, 'Version switch submitted.', 'تم إرسال طلب تبديل الإصدار.'),
                        ),
                    })
                  }
                >
                  {bi(locale, 'Switch version', 'تبديل الإصدار')}
                </Button>
              </CardBody>
            </Card>
          )}

          {engine === 'postgresql' && (
            <Card>
              <CardHeader title={bi(locale, 'Move data directory', 'نقل مجلد البيانات')} />
              <CardBody className="flex flex-wrap items-end gap-4">
                <Field label={bi(locale, 'New data directory path', 'مسار مجلد البيانات الجديد')} className="flex-1 min-w-[260px]">
                  {({ id }) => (
                    <Input
                      id={id}
                      technicalLtr
                      placeholder="/srv/postgresql"
                      value={pgDataTarget}
                      onChange={e => setPgDataTarget(e.target.value)}
                      disabled={locked}
                    />
                  )}
                </Field>
                <Button
                  size="sm"
                  variant="primary"
                  disabled={locked || !pgDataTarget.trim()}
                  onClick={() =>
                    setConfirmState({
                      title: bi(locale, 'Move PostgreSQL data directory?', 'نقل مجلد بيانات PostgreSQL؟'),
                      description: bi(locale, 'PostgreSQL stops until the copy finishes and passes its check, and sites lose it meanwhile. The old directory stays until you delete it.', 'تتوقف PostgreSQL حتى يكتمل النسخ والتحقق، وتفقدها المواقع خلال ذلك. يبقى المجلد القديم حتى تحذفه.'),
                      targetLabel: pgDataTarget.trim(),
                      destructive: true,
                      confirmLabel: bi(locale, 'Move data directory', 'نقل المجلد'),
                      onConfirm: () =>
                        runAction(
                          () => apiPost(`${base}/data-directory`, { target: pgDataTarget.trim(), confirmation: pgDataTarget.trim() }),
                          bi(locale, 'Data directory move submitted.', 'تم إرسال مهمة نقل مجلد البيانات.'),
                        ),
                    })
                  }
                >
                  {bi(locale, 'Move directory', 'نقل المجلد')}
                </Button>
              </CardBody>
            </Card>
          )}
        </div>
      ),
    },
  ]

  if (engine === 'redis') {
    tabItems.push({
      value: 'keys',
      label: bi(locale, 'Key explorer', 'مستكشف المفاتيح'),
      content: (
        <div className="space-y-6">
          <Card>
            <CardHeader title={bi(locale, 'Set or update key', 'إضافة أو تحديث مفتاح')} />
            <CardBody className="space-y-4">
              <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4">
                <Field label={bi(locale, 'Database', 'قاعدة البيانات')}>
                  {({ id }) => <Select id={id} value={redisDb} onValueChange={setRedisDb} options={redisDbOptions} />}
                </Field>
                <Field label={bi(locale, 'Key name', 'اسم المفتاح')}>
                  {({ id }) => <Input id={id} technicalLtr value={keyName} onChange={e => setKeyName(e.target.value)} disabled={locked} />}
                </Field>
                <Field label={bi(locale, 'Value', 'القيمة')}>
                  {({ id }) => <Input id={id} technicalLtr value={keyValue} onChange={e => setKeyValue(e.target.value)} disabled={locked} />}
                </Field>
                <Field label={bi(locale, 'TTL (seconds, optional)', 'المدة (بالثواني، اختياري)')}>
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
                    }, bi(locale, 'Key saved.', 'تم حفظ المفتاح.'), false)
                  }
                >
                  {bi(locale, 'Save key', 'حفظ المفتاح')}
                </Button>
                <Button
                  size="sm"
                  variant="danger"
                  disabled={locked}
                  onClick={() =>
                    setConfirmState({
                      title: biTpl(locale, 'Flush Redis database {db}?', 'مسح قاعدة بيانات Redis رقم {db}؟', { db: redisDb }),
                      description: bi(locale, 'Every key in this database is deleted. This cannot be undone.', 'تُحذف جميع المفاتيح في هذه القاعدة، ولا يمكن التراجع.'),
                      targetLabel: redisDb,
                      destructive: true,
                      confirmLabel: bi(locale, 'Flush DB', 'مسح القاعدة'),
                      onConfirm: () =>
                        runAction(async () => {
                          await apiPost(`${base}/flush`, { db: Number(redisDb), confirmation: redisDb })
                          setRedisKeys([])
                        }, bi(locale, 'Database flushed.', 'تم مسح قاعدة البيانات.')),
                    })
                  }
                >
                  {bi(locale, 'Flush selected DB', 'مسح القاعدة المحددة')}
                </Button>
                <Button
                  size="sm"
                  variant="danger"
                  disabled={locked}
                  onClick={() =>
                    setConfirmState({
                      title: bi(locale, 'Flush all Redis databases?', 'مسح جميع قواعد بيانات Redis؟'),
                      description: bi(locale, 'Every key in every Redis database is deleted. This cannot be undone.', 'تُحذف جميع المفاتيح في كل قواعد بيانات Redis، ولا يمكن التراجع.'),
                      targetLabel: bi(locale, 'All databases', 'كل قواعد البيانات'),
                      destructive: true,
                      confirmLabel: bi(locale, 'Flush all', 'مسح الكل'),
                      onConfirm: () =>
                        runAction(async () => {
                          await apiPost(`${base}/flush`, { db: null, confirmation: 'all' })
                          setRedisKeys([])
                        }, bi(locale, 'All Redis databases flushed.', 'تم مسح جميع قواعد البيانات.')),
                    })
                  }
                >
                  {bi(locale, 'Flush all DBs', 'مسح جميع القواعد')}
                </Button>
              </div>
            </CardBody>
          </Card>

          <DataTable
            rows={redisKeys}
            columns={redisKeyColumns}
            getRowId={(r, ) => r.key ?? `bin-${r.type}-${r.length ?? 0}`}
            searchable={false}
            emptyTitle={bi(locale, 'No keys loaded', 'لم يتم تحميل أي مفاتيح')}
            emptyDescription={bi(locale, 'Choose a database and scan keys to inspect values.', 'اختر قاعدة بيانات وابدأ فحص المفاتيح لعرض القيم.')}
            toolbarExtra={
              <div className="flex flex-wrap items-center gap-2">
                <Input
                  technicalLtr
                  placeholder={bi(locale, 'Pattern (e.g. session:*)', 'النمط (مثل session:*)')}
                  value={redisMatch}
                  onChange={e => setRedisMatch(e.target.value)}
                  className="w-48"
                />
                <Button size="sm" variant="secondary" disabled={locked} onClick={() => void fetchRedisKeys('0')}>
                  {bi(locale, 'Scan keys', 'فحص المفاتيح')}
                </Button>
                {redisCursor !== '0' && (
                  <Button size="sm" variant="secondary" disabled={locked} onClick={() => void fetchRedisKeys(redisCursor)}>
                    {bi(locale, 'Load more', 'تحميل المزيد')}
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
      label: bi(locale, 'Databases & import', 'قواعد البيانات والاستيراد'),
      content: (
        <div className="space-y-6">
          <Card>
            <CardHeader title={bi(locale, 'Create MongoDB database & user', 'إنشاء قاعدة بيانات ومستخدم MongoDB')} />
            <CardBody className="space-y-4">
              <div className="grid grid-cols-1 sm:grid-cols-3 gap-4">
                <Field label={bi(locale, 'Database name', 'اسم قاعدة البيانات')}>
                  {({ id }) => <Input id={id} technicalLtr value={newDbName} onChange={e => setNewDbName(e.target.value)} disabled={locked} />}
                </Field>
                <Field label={bi(locale, 'Username', 'اسم المستخدم')}>
                  {({ id }) => <Input id={id} technicalLtr value={newDbUser} onChange={e => setNewDbUser(e.target.value)} disabled={locked} />}
                </Field>
                <Field label={bi(locale, 'Password', 'كلمة المرور')}>
                  {({ id }) => <Input id={id} type="password" allowPasswordToggle technicalLtr value={newDbPass} onChange={e => setNewDbPass(e.target.value)} disabled={locked} />}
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
                  }, bi(locale, 'MongoDB database created.', 'تم إنشاء قاعدة بيانات MongoDB.'))
                }
              >
                {bi(locale, 'Create database', 'إنشاء قاعدة البيانات')}
              </Button>
            </CardBody>
          </Card>

          <DataTable
            rows={mongoDbRows}
            columns={mongoDbColumns}
            getRowId={r => r.name}
            getRowLabel={r => r.name}
            emptyTitle={bi(locale, 'No databases yet', 'لا توجد قواعد بيانات بعد')}
            emptyDescription={bi(locale, 'Create a MongoDB database above or import an archive.', 'أنشئ قاعدة بيانات أعلاه أو استورد أرشيفاً.')}
          />

          <Card>
            <CardHeader title={bi(locale, 'Import mongodump archive (.gz)', 'استيراد أرشيف mongodump (.gz)')} />
            <CardBody className="flex flex-wrap items-center gap-4">
              <input
                type="file"
                accept=".gz"
                disabled={locked}
                onChange={e => setImportFile(e.target.files?.[0] ?? null)}
                aria-label={bi(locale, 'Archive file', 'ملف الأرشيف')}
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
                  ? biTpl(locale, 'Uploading {pct}%', 'جارٍ الرفع {pct}%', { pct: uploadPercent })
                  : bi(locale, 'Upload archive', 'رفع الأرشيف')}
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
      label: bi(locale, 'Backups', 'النسخ الاحتياطية'),
      content: (
        <DataTable
          rows={data?.backups ?? []}
          columns={backupColumns}
          getRowId={r => r.name}
          getRowLabel={r => r.name}
          emptyTitle={bi(locale, 'No backups yet', 'لا توجد نسخ احتياطية بعد')}
          emptyDescription={bi(locale, 'Create a snapshot to enable point-in-time restore.', 'أنشئ نسخة احتياطية لتمكين الاستعادة.')}
          toolbarExtra={
            <Button
              size="sm"
              variant="primary"
              disabled={locked}
              onClick={() =>
                void runAction(
                  () => apiPost(`${base}/backup`, engine === 'mongodb' ? { database: null } : {}),
                  bi(locale, 'Backup job submitted.', 'تم إرسال مهمة النسخ الاحتياطي.'),
                )
              }
            >
              {bi(locale, 'Create backup', 'إنشاء نسخة احتياطية')}
            </Button>
          }
        />
      ),
    })
  }

  tabItems.push(
    {
      value: 'config',
      label: bi(locale, 'Configuration file', 'ملف الإعدادات'),
      content: (
        <div className="space-y-6">
          <Card>
            <CardHeader
              title={filePath ? <Tech>{filePath}</Tech> : bi(locale, 'Configuration file', 'ملف الإعدادات')}
              actions={
                <div className="flex gap-2">
                  <Button size="sm" variant="secondary" disabled={busy || !installed} onClick={() => void loadConfigFile('config')}>
                    {bi(locale, 'Load file', 'تحميل الملف')}
                  </Button>
                  <Button size="sm" variant="primary" disabled={locked || !fileRevision} onClick={() => saveConfigFile('config')}>
                    {bi(locale, 'Save file', 'حفظ الملف')}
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
                aria-label={bi(locale, 'Configuration file contents', 'محتوى ملف الإعدادات')}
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
                      {bi(locale, 'Load pg_hba.conf', 'تحميل pg_hba.conf')}
                    </Button>
                    <Button size="sm" variant="primary" disabled={locked || !hbaRevision} onClick={() => saveConfigFile('hba')}>
                      {bi(locale, 'Save pg_hba.conf', 'حفظ pg_hba.conf')}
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
      label: bi(locale, 'Logs', 'السجلات'),
      content: (
        <Card>
          <CardHeader
            title={logPath ? <Tech>{logPath}</Tech> : bi(locale, 'Service log', 'سجل الخدمة')}
            actions={
              <Button size="sm" variant="secondary" disabled={locked} onClick={() => void loadLogs()}>
                {bi(locale, 'Read log', 'قراءة السجل')}
              </Button>
            }
          />
          <CardBody>
            {logLines === null ? (
              <EmptyState
                title={bi(locale, 'Log not loaded', 'لم يتم تحميل السجل')}
                description={bi(locale, 'Click Read log to fetch the latest lines from the server.', 'اضغط على قراءة السجل لجلب أحدث السطور من الخادم.')}
              />
            ) : (
              <pre
                dir="ltr"
                tabIndex={0}
                className="max-h-80 overflow-auto rounded-control border border-line bg-code text-code-text p-4 text-[13px] leading-[20px] font-mono whitespace-pre-wrap"
              >
                {logLines.length > 0 ? logLines.join('\n') : bi(locale, 'The log is empty.', 'السجل فارغ.')}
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
        targetLabel={confirmState?.targetLabel}
        destructive={confirmState?.destructive}
        confirmLabel={confirmState?.confirmLabel}
        onConfirm={async () => {
          if (confirmState) await confirmState.onConfirm()
        }}
      />
    </div>
  )
}
