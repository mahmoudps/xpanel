import { execFile } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { constants } from 'node:fs'
import { lstat, mkdir, open, readFile, rename, rm, rmdir, stat, unlink } from 'node:fs/promises'
import { dirname, join, posix, win32 } from 'node:path'
import { isWebStatsEngineCheck } from './web-stats-format.ts'
import { fail } from '@xpanel/core'
import type { ConfigTest, HostAction, RenderedFile } from '@xpanel/core'
import { isMailboxExpungeCommand } from '../../../packages/os/src/mailbox-expunge-command.ts'
import { isOpsFileSharingCommand } from '../../../packages/os/src/ops-file-sharing-command.ts'
import { isAccountRepairCommand } from '../../../packages/os/src/account-repair-command.ts'
import { assertSafeArgv, isMailMailboxActionCommand, isMailTraceCommand, isPhpInventoryCommand, isSecurityObservationCommand, isMailQuarantineArgv, isMailQueueCommand, isPackageManagerCommand, isRepairCommand, isSoftwareCenterCommand, isMailLogCommand, isFtpLogCommand, isFtpWhoCommand, isMonitoringCommand, isMailServerCommand, isServiceDetailCommand, isSecurityToolsCommand, isMailboxMaintenanceCommand, isNetworkToolsCommand, isSecHostCommand } from '@xpanel/os'
import { removePinnedHostTree, withOwnedHostFileHandle, withPinnedHostTargetParent } from './host-target-parent.ts'
import { isServiceManagerCommand, isBenchmarkCommand, isComposerCommand, isMailxCommand, isDatabaseEngineCommand, isDatabaseRemoteCommand, isSshHostCommand } from '@xpanel/os'
import { isDatabaseServiceCommand, isDbServiceHostTarget } from '../../../packages/os/src/db-services-command.ts'
import { isAccountDeployCommand, isAccountGitCommand } from './account-git-runner.ts'
import { isLogRotationCommand } from './log-rotation.ts'
import { isPanelAccessCommand } from './panel-access.ts'
import { isPearCommand } from '../../../packages/os/src/pear-command.ts'
import { isRootSslStoreCommand, isSslStoreCommand } from './ssl-store.ts'
import { isServerRoleCommand } from '../../../packages/os/src/server-role-command.ts'
import { isHostToolsCommand } from '../../../packages/os/src/host-tools-command.ts'
import { isAccountRuntimeCommand } from './account-runtime.ts'
import { isOwnerToolCommand } from './owner-tools.ts'
import { isAccountPearCommand } from './account-packages.ts'
import { isSwContainerCommand } from '../../../packages/os/src/sw-container-command.ts'
import { system } from '@xpanel/render'
import { isCtrCommand } from './ctr-command.ts'
import { CTR_REGISTRIES_CONF, CTR_REGISTRIES_DIR } from './ctr-policy-paths.ts'
import { isSwAddonServiceCommand } from '../../../packages/os/src/sw-addon-command.ts'
import { isRpmInstalledIdentityCommand } from '../../../packages/os/src/ops-package-recovery-command.ts'
import { isSourceBuildCommand } from '../../../packages/os/src/source-build-command.ts'
import { isDnssecCommand } from '../../../packages/os/src/dnssec-command.ts'
import { isBoxTrapperCommand } from '../../../packages/os/src/boxtrapper-command.ts'
import { isListGateCommand } from '../../../packages/os/src/list-gate-command.ts'
import { applyObservedUserQuota, validateQuotaFilesystem } from './services/quota.ts'
import { applySiteQuota, isSiteQuotaCommand } from './site-quota.ts'
import { assertHostEffectAuthority, authorizedHostEffect, hasHostEffectAuthority } from './host-effect-authority.ts'
import { isIpAliasCommand } from './ip-aliases.ts'

export interface ConfigTestResult {
  ok: boolean
  code: number
  stdout: string
  stderr: string
}

export interface AccountSliceMetrics {
  uid: number
  cpuUsageUsec: number
  memoryCurrentBytes: number
  ioReadBytes: number
  ioWriteBytes: number
  pidsCurrent: number
  /** Raw `io.max`. Null when the file is absent. `wbps=max` is not a plan cap. */
  ioMax?: string | null
  memoryMax?: string | null
  pidsMax?: string | null
  cpuMax?: string | null
}

export interface AgentExecutor {
  preflight(plan: HostExecutionPlan): Promise<void>
  writeFile(file: RenderedFile): Promise<void>
  readFile(path: string): Promise<string | null>
  removePath(path: string): Promise<void>
  runTest(test: ConfigTest): Promise<ConfigTestResult>
  runAction(action: HostAction): Promise<void>
  runCommand(argv: string[]): Promise<ConfigTestResult>
  readSliceMetrics(uid: number): Promise<AccountSliceMetrics | null>
}

export interface HostExecutionPlan {
  files: readonly RenderedFile[]
  preActions: readonly HostAction[]
  postActions: readonly HostAction[]
}

export interface FakeUserEntry {
  uid: number
  gid: number
  home: string
  shell: string
}

export interface FakeQuotaEntry {
  blockSoftKb: number
  blockHardKb: number
  filesystem: string
}

const isReadonlyQuotaObservation = (argv: readonly string[]): boolean => {
  const findMount = argv.length === 7 && argv[0] === '/usr/bin/findmnt' && argv[1] === '--noheadings'
    && argv[2] === '--raw' && argv[3] === '--output' && ['TARGET', 'SOURCE', 'FSTYPE', 'OPTIONS'].includes(argv[4] ?? '') && argv[5] === '--target'
  const quotaState = argv.length === 5 && argv[0] === '/usr/sbin/quotaon' && argv[1] === '--print-state'
    && argv[2] === '--verbose' && argv[3] === '--user'
  if (!findMount && !quotaState) return false
  try { validateQuotaFilesystem(argv[argv.length - 1]); return true } catch { return false }
}

const WEB_STACK_UNITS = new Set(['nginx', 'nginx.service', 'apache2', 'apache2.service', 'httpd', 'httpd.service', 'lshttpd', 'lshttpd.service', 'lsws', 'lsws.service'])
const WEB_STACK_ACTIONS = new Set(['start', 'stop', 'restart', 'reload', 'enable', 'disable'])
const WEB_STACK_SHOW_PROPS = new Set(['LoadState', 'LoadState,ActiveState', 'Id,LoadState,ActiveState,UnitFileState', 'ActiveState'])
const WEB_STACK_APACHE_MODS = new Set(['rewrite', 'ssl', 'headers', 'proxy_fcgi', 'remoteip', 'expires', 'deflate', 'security2', 'evasive'])
const WEB_STACK_PHP_BIN_RE = /^\/(?:usr\/bin\/php(?:7\.4|8\.[0-4])|opt\/remi\/php(?:74|8[0-4])\/root\/usr\/bin\/php|usr\/local\/lsws\/lsphp(?:74|8[0-4])\/bin\/lsphp)$/
const isWebStackOrOlsCommand = (argv: readonly unknown[]): boolean => {
  if (!Array.isArray(argv) || argv.some(v => typeof v !== 'string')) return false
  const words = argv as string[]
  if (words.length === 2 && (words[0] === '/usr/sbin/apache2ctl' || words[0] === '/usr/sbin/apachectl') && words[1] === '-M') return true
  if (words.length === 2 && (words[0] === '/usr/sbin/a2enmod' || words[0] === '/usr/sbin/a2dismod') && WEB_STACK_APACHE_MODS.has(words[1]!)) return true
  if (words.length === 2 && WEB_STACK_PHP_BIN_RE.test(words[0]!) && words[1] === '-m') return true
  if (words.length === 2 && words[0] === '/usr/local/lsws/bin/lswsctrl' && words[1] === 'configtest') return true
  if (words[0] !== '/usr/bin/systemctl') return false
  if (words.length === 4 && WEB_STACK_ACTIONS.has(words[1]!) && words[2] === '--' && WEB_STACK_UNITS.has(words[3]!)) return true
  return words.length === 6 && words[1] === 'show' && words[2] === '--no-pager' && words[3]!.startsWith('--property=')
    && WEB_STACK_SHOW_PROPS.has(words[3]!.slice('--property='.length)) && words[4] === '--' && WEB_STACK_UNITS.has(words[5]!)
}

/** Command grammars reviewed and exported from @xpanel/os; only these run through the root service boundary. */
const isReviewedServiceCommand = (argv: readonly unknown[]): boolean =>
  argv.every((item): item is string => typeof item === 'string') && (
  isServiceManagerCommand(argv)
  || isMailxCommand(argv)
  || isDatabaseEngineCommand(argv)
  || isDatabaseServiceCommand(argv)
  || isDatabaseRemoteCommand(argv)
  || isSwContainerCommand(argv)
  || isCtrCommand(argv)
  || isSwAddonServiceCommand(argv)
  || isBenchmarkCommand(argv)
  || isAccountGitCommand(argv)
  || isAccountDeployCommand(argv)
  || isAccountRuntimeCommand(argv)
  || isOwnerToolCommand(argv)
  || isAccountPearCommand(argv)
  || isComposerCommand(argv)
  || isRpmInstalledIdentityCommand(argv)
  || isSourceBuildCommand(argv)
  || isPhpInventoryCommand(argv)
  || isSecurityObservationCommand(argv)
  || isSshHostCommand(argv)
  || isWebStatsEngineCheck(argv)
  || isMailQuarantineArgv(argv)
  || isMailQueueCommand(argv)
  || isPackageManagerCommand(argv)
  || isRepairCommand(argv)
  || isSoftwareCenterCommand(argv)
  || isMailLogCommand(argv)
  || isFtpLogCommand(argv)
  || isFtpWhoCommand(argv)
  || isMonitoringCommand(argv)
  || isMailServerCommand(argv)
  || isServiceDetailCommand(argv)
  || isSecurityToolsCommand(argv)
  || isMailboxMaintenanceCommand(argv)
  || isMailboxExpungeCommand(argv)
  || isOpsFileSharingCommand(argv)
  || isAccountRepairCommand(argv)
  || isMailTraceCommand(argv)
  || isMailMailboxActionCommand(argv)
  || isNetworkToolsCommand(argv)
  || isSecHostCommand(argv)
  || isLogRotationCommand(argv)
  || isPanelAccessCommand(argv)
  || isPearCommand(argv)
  || isIpAliasCommand(argv)
  || isSslStoreCommand(argv)
  || isRootSslStoreCommand(argv)
  || isDnssecCommand(argv)
  || isBoxTrapperCommand(argv)
  || isListGateCommand(argv)
  || isWebStackOrOlsCommand(argv)
  || isServerRoleCommand(argv)
  || isHostToolsCommand(argv)
  || isSiteQuotaCommand(argv))

const assertValidCommandArgv = (argv: readonly string[]): void => {
  const head = Array.isArray(argv) ? argv[0] : undefined
  if (!head) {
    fail('VALIDATION', 'argv must be a non-empty array')
  }
  // Finite reviewed grammars admit only their literal flags and bounded identities.
  // Generic SAFE_ARG remains unchanged for all other commands.
  if (isReviewedServiceCommand(argv)) return
  const normalized = head.startsWith('/') ? [...argv] : [`/usr/sbin/${head}`, ...argv.slice(1)]
  assertSafeArgv(normalized)
}
export class FakeHostExecutor implements AgentExecutor {
  /** Memory-only simulation supports the plan; it does not certify host capabilities. */
  async preflight(_plan: HostExecutionPlan): Promise<void> {}
  readonly files = new Map<string, RenderedFile>()
  readonly dirs = new Map<string, { mode: number; owner: string; group: string }>()
  readonly groups = new Map<string, number>()
  readonly users = new Map<string, FakeUserEntry>()
  readonly quotas = new Map<string, FakeQuotaEntry>()
  readonly units = new Map<string, { enabled: boolean; active: boolean; properties: Record<string, string> }>()
  readonly executedTests: ConfigTest[] = []
  readonly executedActions: HostAction[] = []
  readonly executedCommands: string[][] = []
  readonly sqlStatements: { engine: 'mariadb' | 'postgresql'; statement: string }[] = []
  readonly sliceMetrics = new Map<number, AccountSliceMetrics>()
  /** Declared `nginx -v` answer (stderr) of the modeled host. */
  nginxVersion = 'nginx version: nginx/1.24.0\n'

  private failingTests = new Map<string, string>()
  private failingCommands = new Map<string, { code: number; stderr: string; stdout: string }>()

  /** Simulates a failing `ConfigTest` (e.g., `nginx` or `apache`) with the given stderr message. */
  failConfigTest(name: string, stderr = `${name}: configuration test failed`): void {
    this.failingTests.set(name, stderr)
  }

  clearConfigTestFailures(): void {
    this.failingTests.clear()
  }

  /** Simulates a non-zero exit code for any `runCommand` whose argv matches `match`. */
  failCommand(match: string, code = 1, stderr = `command failed: ${match}`, stdout = ''): void {
    this.failingCommands.set(match, { code, stderr, stdout })
  }

  clearCommandFailures(): void {
    this.failingCommands.clear()
  }

  async writeFile(file: RenderedFile): Promise<void> {
    this.files.set(file.path, { ...file })
  }

  async readFile(path: string): Promise<string | null> {
    return this.files.get(path)?.content ?? null
  }

  async removePath(path: string): Promise<void> {
    this.files.delete(path)
    this.dirs.delete(path)
    for (const k of [...this.files.keys()]) {
      if (k.startsWith(`${path}/`)) this.files.delete(k)
    }
    for (const k of [...this.dirs.keys()]) {
      if (k.startsWith(`${path}/`)) this.dirs.delete(k)
    }
  }

  async runTest(test: ConfigTest): Promise<ConfigTestResult> {
    assertValidCommandArgv(test.argv)
    this.executedTests.push({ name: test.name, argv: [...test.argv] })
    const err = this.failingTests.get(test.name)
    if (err !== undefined) {
      return { ok: false, code: 1, stdout: '', stderr: err }
    }
    return { ok: true, code: 0, stdout: 'syntax ok', stderr: '' }
  }

  async runAction(action: HostAction): Promise<void> {
    this.executedActions.push(action)
    switch (action.kind) {
      case 'ensure-group':
        this.groups.set(action.name, action.gid)
        return
      case 'ensure-user':
        this.users.set(action.name, {
          uid: action.uid,
          gid: action.gid,
          home: action.home,
          shell: action.shell,
        })
        return
      case 'delete-user':
        this.users.delete(action.name)
        return
      case 'site-quota':
        return
      case 'ensure-dir':
        this.dirs.set(action.path, { mode: action.mode, owner: action.owner, group: action.group })
        return
      case 'remove-path':
        await this.removePath(action.path)
        return
      case 'set-quota':
        if (action.blockSoftKb === 0 && action.blockHardKb === 0) {
          this.quotas.delete(action.user)
        } else {
          this.quotas.set(action.user, {
            blockSoftKb: action.blockSoftKb,
            blockHardKb: action.blockHardKb,
            filesystem: action.filesystem,
          })
        }
        return
      case 'systemd-daemon-reload':
        return
      case 'systemd': {
        // As systemd: a socket unit has no reload job.
        if (action.verb === 'reload' && action.unit.endsWith('.socket')) fail('CONFIG_TEST_FAILED', `systemctl reload ${action.unit} failed: Job type reload is not applicable for unit ${action.unit}.`)
        const cur = this.units.get(action.unit) ?? { enabled: false, active: false, properties: {} }
        if (action.verb === 'enable') cur.enabled = true
        else if (action.verb === 'disable') cur.enabled = false
        else if (action.verb === 'start' || action.verb === 'restart' || action.verb === 'reload') cur.active = true
        else if (action.verb === 'stop') cur.active = false
        this.units.set(action.unit, cur)
        return
      }
      case 'systemd-set-property': {
        const cur = this.units.get(action.unit) ?? { enabled: false, active: true, properties: {} }
        Object.assign(cur.properties, action.properties)
        this.units.set(action.unit, cur)
        return
      }
      case 'exec':
        assertValidCommandArgv(action.argv)
        return
      case 'sql':
        for (const statement of action.statements) {
          this.sqlStatements.push({ engine: action.engine, statement })
        }
        return
    }
  }

  async runCommand(argv: string[]): Promise<ConfigTestResult> {
    assertValidCommandArgv(argv)
    this.executedCommands.push([...argv])
    const joined = argv.join(' ')
    for (const [match, failure] of this.failingCommands) {
      if (joined.includes(match) || argv.some((token) => token.includes(match))) {
        return {
          ok: failure.code === 0,
          code: failure.code,
          stdout: failure.stdout,
          stderr: failure.stderr,
        }
      }
    }
    // Declared cron fixture state only: no synthetic completed run or timestamps.
    if (argv[0] === '/usr/bin/systemctl' && argv[1] === 'show' && /^xpanel-cron-[a-z0-9_-]+\.(?:timer|service)$/.test(argv[2] ?? '') && argv.slice(3).every(value => value.startsWith('--property='))) {
      const unit = argv[2]!, declared = [...this.files.keys()].some(path => path.endsWith('/' + unit))
      const current = this.units.get(unit)
      const values: Record<string, string> = {
        LoadState: declared ? 'loaded' : 'not-found', ActiveState: current?.active ? 'active' : 'inactive',
        UnitFileState: current?.enabled ? 'enabled' : 'disabled', SubState: current?.active ? 'running' : 'dead',
        LastTriggerUSec: '', NextElapseUSecRealtime: '', Result: '', ExecMainStatus: '0',
        ExecMainStartTimestamp: '', ExecMainStartTimestampMonotonic: '0', ExecMainExitTimestampMonotonic: '0',
        ...current?.properties,
      }
      if (!declared) values.LoadState = 'not-found'
      return { ok: true, code: 0, stdout: argv.slice(3).map(value => { const key = value.slice('--property='.length); return key + '=' + (values[key] ?? '') }).join('\n') + '\n', stderr: '' }
    }
    if (argv.length === 4 && argv[0] === '/usr/bin/systemctl' && argv[1] === 'start' && argv[2] === '--no-block' && /^xpanel-cron-[a-z0-9_-]+\.service$/.test(argv[3] ?? '')) {
      const unit = argv[3]!
      if (![...this.files.keys()].some(path => path.endsWith('/' + unit))) return { ok: false, code: 5, stdout: '', stderr: 'declared cron unit not found' }
      const current = this.units.get(unit) ?? { enabled: false, active: false, properties: {} }
      current.active = true
      this.units.set(unit, current)
      return { ok: true, code: 0, stdout: '', stderr: '' }
    }
    if (argv.length === 2 && argv[1] === '-v' && /(?:^|\/)nginx$/.test(argv[0] ?? '')) return { ok: true, code: 0, stdout: '', stderr: this.nginxVersion }
    return {
      ok: true,
      code: 0,
      stdout: `[jailshell] ${joined}\n`,
      stderr: '',
    }
  }

  async readSliceMetrics(uid: number): Promise<AccountSliceMetrics | null> {
    return (
      this.sliceMetrics.get(uid) ?? {
        uid,
        cpuUsageUsec: 0,
        memoryCurrentBytes: 0,
        ioReadBytes: 0,
        ioWriteBytes: 0,
        pidsCurrent: 0,
        ioMax: null,
      }
    )
  }
}

export interface LinuxExecutorOptions {
  timeoutMs?: number
  maxOutputBytes?: number
  sqlRunner?: (engine: 'mariadb' | 'postgresql', statements: string[]) => Promise<void>
  /** Reviewed root-owned host targets, supplied independently of desired state and render output. */
  trustedHostTargets?: readonly TrustedHostTarget[]
  /** Optional reviewed host target policy for daemon-managed system configuration roots. */
  trustedHostTargetMatcher?: (path: string, operation: HostTargetOperation) => boolean
}

const SYSTEM_CONFIG_PREFIXES: readonly string[] = [
  '/etc/nginx/',
  '/etc/apache2/',
  // EL: Apache, Remi PHP and PowerDNS keep their configuration here
  '/etc/httpd/',
  '/usr/local/lsws/conf/',
  '/etc/php/',
  '/etc/opt/remi/',
  '/etc/xpanel/php-fpm/',
  '/etc/xpanel/ssl/',
  '/etc/xpanel/modsecurity/',
  '/etc/xpanel/userdata/',
  '/etc/xpanel/tasks/',
  '/etc/xpanel/frp/',
  '/etc/xpanel/runtime/',
  '/etc/systemd/system/',
  '/run/systemd/system/',
  '/etc/sysctl.d/',
  '/etc/ssh/sshd_config.d/',
  '/etc/nftables.d/',
  '/etc/dovecot/',
  '/etc/postfix/',
  '/etc/opendkim/',
  '/etc/pure-ftpd/',
  '/etc/powerdns/',
  '/etc/pdns/',
  '/var/lib/powerdns/',
  '/var/lib/xpanel/acme/',
  '/var/lib/xpanel/staging/',
  '/var/cache/xpanel/',
  '/var/log/xpanel/',
  '/var/log/apache2/',
  '/var/log/httpd/',
  '/var/log/nginx/',
  '/var/www/xpanel-default/',
  '/var/www/xpanel-acme/',
  '/usr/share/xpanel/',
  '/var/run/php/',
  '/run/php/',
  '/run/xpanel-fpm/',
]

const SYSTEM_EXACT_TARGETS = new Set<string>([
  '/usr/local/bin/xpanel-jailshell',
  // Shell jail (packages/render/src/system/shell-jail.ts): the entry script and its one sudo rule
  '/usr/local/sbin/xpanel-jail-enter',
  '/etc/sudoers.d/xpanel-shell-jail',
  // Compiler Access (packages/render/src/system/compiler.ts): the script and its package-manager hooks
  '/usr/local/sbin/xpanel-compiler-access',
  '/usr/local/sbin/xpanel-host-task',
  '/usr/local/sbin/xpanel-sieve-execute',
  '/usr/local/sbin/xpanel-sieve-execute/xpanel-boxtrapper',
  '/usr/local/sbin/xpanel-sieve-execute/xpanel-list-gate',
  '/etc/dpkg/dpkg.cfg.d/xpanel-compiler-access',
  '/etc/dnf/plugins/post-transaction-actions.d/xpanel-compiler-access.action',
  '/etc/dnf/plugins/post-transaction-actions.d/xpanel-source-builds.action',
  // Traceroute Access and Shell Fork Bomb Protection (packages/render/src/system/host-access.ts)
  '/usr/local/sbin/xpanel-traceroute-access',
  '/etc/security/limits.d/90-xpanel-fork-bomb.conf',
  // Server log rotation (packages/render extended renderLogrotateConfig)
  '/etc/logrotate.d/xpanel',
  '/opt/xpanel/bin/jailshell',
  '/etc/nginx',
  '/etc/apache2',
  '/etc/httpd',
  '/etc/opt/remi',
  '/etc/dovecot',
  '/etc/postfix',
  '/etc/opendkim',
  '/etc/opendkim.conf',
  '/etc/pure-ftpd',
  '/etc/powerdns',
  '/etc/pdns',
  '/etc/xpanel/php-fpm',
  '/etc/xpanel/ssl',
  '/etc/xpanel/modsecurity',
  '/etc/xpanel/userdata',
  '/etc/xpanel/tasks',
  '/etc/xpanel/frp',
  '/etc/xpanel/runtime',
  '/var/lib/powerdns',
  '/var/lib/powerdns/zones',
  '/var/lib/xpanel/acme',
  '/var/cache/xpanel',
  '/var/cache/xpanel/nginx',
  '/var/log/xpanel',
  '/var/log/xpanel/nginx',
  '/var/log/xpanel/apache',
  '/var/log/xpanel/php-fpm',
  '/var/log/apache2',
  '/var/log/httpd',
  '/var/log/nginx',
  '/var/www/xpanel-default',
  '/var/www/xpanel-acme',
  '/usr/share/xpanel',
  '/usr/share/xpanel/suspended',
  '/usr/share/xpanel/default',
  '/var/run/php',
  '/run/php',
  '/run/xpanel-fpm',
])

/** Read-only host facts. A path is granted only when it is listed here, and no other /proc path is readable. */
const HOST_MEASUREMENT_READS = new Set<string>([
  '/proc/loadavg', '/proc/meminfo', '/proc/uptime', '/proc/cpuinfo',
  '/proc/stat', '/proc/net/dev',
  '/proc/self/mountinfo',
  '/etc/os-release', '/usr/lib/os-release', '/opt/xpanel/VERSION',
  '/etc/resolv.conf', '/proc/sys/kernel/hostname', '/sys/fs/selinux/enforce',
  '/run/reboot-required',
  '/sys/fs/cgroup/xpanel.slice/cgroup.subtree_control',
  '/sys/fs/cgroup/cgroup.subtree_control',
  '/proc/partitions',
])
/** Block-device identity attributes (`uevent`, `dev`) that resolve an IO target to the whole disk io.max accepts. */
const BLOCK_DEVICE_FACT_RE = /^\/sys\/(?:dev\/block\/[1-9][0-9]{0,3}:(?:0|[1-9][0-9]{0,6})\/(?:uevent|slaves\/[A-Za-z0-9][A-Za-z0-9_-]{0,31}\/dev)|block\/[A-Za-z0-9][A-Za-z0-9_-]{0,31}(?:\/[A-Za-z0-9][A-Za-z0-9_-]{0,31})?\/dev)$/
const isHostMeasurementRead = (path: string): boolean => HOST_MEASUREMENT_READS.has(path) || BLOCK_DEVICE_FACT_RE.test(path)

/** systemd drop-in directories such as user-<uid>.slice.d. The parent unit dir already exists. */
export const SYSTEMD_DROPIN_DIR_RE = /\/[^/]+\.(?:slice|service|socket|timer)\.d$/

const isEnoent = (err: unknown): boolean => {
  if ((err as NodeJS.ErrnoException).code === 'ENOENT') return true
  return err instanceof Error && err.message.includes('ENOENT')
}

const ACCOUNT_HOME_DIR_RE = /^\/home[1-9]?[0-9]?\/[a-z_][a-z0-9_-]{0,31}(?:\/(?:public_html|logs|tmp|mail|etc|ssl|\.ssh|cgi-bin))?$/
/** One mailbox Maildir root. Removal is recursive; nested cur/new/tmp paths are not separate grants. */
export const MAILDIR_BOX_RE = /^\/home[1-9]?[0-9]?\/[a-z_][a-z0-9_-]{0,31}\/mail\/[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?)+\/[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/
/** The per-domain directory that holds an account's Maildirs. */
const MAIL_DOMAIN_DIR_RE = /^\/home[1-9]?[0-9]?\/[a-z_][a-z0-9_-]{0,31}\/mail\/[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?)+$/
/** A mailbox's active Sieve script; the writer walks the account-owned parents without following links. */
/** systemd's runtime set-property drop-in directory of one account slice; the only reviewed tree removal. */
export const SLICE_CONTROL_DIR_RE = /^\/(?:etc|run)\/systemd\/system\.control\/xpanel-(?:[1-9][0-9]{3}|[1-5][0-9]{4}|60000)\.slice\.d$/
export const isSliceControlDirPath = (path: string): boolean => SLICE_CONTROL_DIR_RE.test(path)
/** Exact account home root; termination removes its tree after the user is deleted. */
export const ACCOUNT_HOME_ROOT_RE = /^\/home[1-9]?[0-9]?\/[a-z_][a-z0-9_-]{0,31}$/
export const isAccountHomeRootPath = (path: string): boolean => ACCOUNT_HOME_ROOT_RE.test(path)
/**
 * Generated per-account directories the termination plan removes as trees. Each pattern is the exact
 * shape the renderer creates; no arbitrary path or nested entry is admitted.
 */
export const GENERATED_ACCOUNT_TREE_RES: readonly RegExp[] = Object.freeze([
  /^\/home[1-9]?[0-9]?\/[a-z_][a-z0-9_-]{0,31}$/,
  /^\/home[1-9]?[0-9]?\/\.xpanel-move-[a-z][a-z0-9]{0,15}$/,
  /^\/var\/log\/xpanel\/[a-z_][a-z0-9_-]{0,31}$/,
  /^\/var\/log\/xpanel\/[a-z][a-z0-9-]{0,16}\/[a-z_][a-z0-9_-]{0,31}$/,
  /^\/etc\/xpanel\/runtime\/[a-z_][a-z0-9_-]{0,31}$/,
  /^\/etc\/xpanel\/cron\/[a-z][a-z0-9]{0,15}$/,
  /^\/run\/xpanel-fpm\/[a-z_][a-z0-9_-]{0,31}-[5-9]\.[0-9]{1,2}$/,
  /^\/run\/xpanel-ctr\/[a-z_][a-z0-9_-]{0,31}$/,
])
/** Service-owned log directories that are never an account tree. */
export const SHARED_LOG_DIR_NAMES: ReadonlySet<string> = new Set(['nginx', 'apache', 'php-fpm', 'php', 'mail', 'postfix', 'dovecot', 'pure-ftpd', 'opendkim', 'xpanel'])
const ACCOUNT_LOG_DIR_RE = /^\/var\/log\/xpanel\/([A-Za-z0-9_-]+)$/
export const isGeneratedAccountTreePath = (path: string): boolean => {
  const logDir = ACCOUNT_LOG_DIR_RE.exec(path)
  if (logDir && SHARED_LOG_DIR_NAMES.has(logDir[1]!)) return false
  return GENERATED_ACCOUNT_TREE_RES.some(pattern => pattern.test(path))
}
export const MAILBOX_SIEVE_RE = /^\/home[1-9]?[0-9]?\/[a-z_][a-z0-9_-]{0,31}\/mail\/[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?)+\/[A-Za-z0-9][A-Za-z0-9._-]{0,63}\/\.dovecot\.sieve$/
const ACCOUNT_MANAGED_WRAPPER_RE = /^\/home[1-9]?[0-9]?\/[a-z_][a-z0-9_-]{0,31}\/(?:cgi-bin\/php\.cgi|(?:public_html\/)?\.user\.ini)$/

/**
 * Reviewed production host-target policy for `xpanel-agent`: permits managed system config
 * roots and initial account directory scaffolding while refusing arbitrary tenant content I/O.
 */
export const createProductionHostTargetMatcher = (): ((path: string, operation: HostTargetOperation) => boolean) => {
  return (path: string, operation: HostTargetOperation): boolean => {
    // Saved server host name (renderHostnameChange); /etc/hosts keeps its unrelated lines.
    if (path === '/etc/hostname' || path === '/etc/hosts') return operation === 'read' || operation === 'write' || operation === 'remove'
    // Server operations (packages/render/src/system/resolver.ts, aliases.ts): resolv.conf, the NetworkManager opt-out and /etc/aliases.
    if (path === '/etc/resolv.conf' || path === '/etc/aliases' || path === '/etc/NetworkManager/conf.d/90-xpanel-dns.conf') return operation === 'read' || operation === 'write' || operation === 'remove'
    if (isHostMeasurementRead(path)) return operation === 'read'
    if (isDbServiceHostTarget(path, operation)) return true
    if (path === '/etc/xpanel/account-probe' || path === '/etc/xpanel/account-probe/runtime'
      || path === '/run/xpanel-account-probe' || /^\/run\/xpanel-account-probe\/(?:[1-9][0-9]{3}|[1-5][0-9]{4}|60000)$/.test(path)) return operation === 'ensure-directory'
    if (path === '/etc/xpanel/account-probe/probe.php') return operation === 'read' || operation === 'write' || operation === 'remove'
    if (path === '/etc/xpanel/runtime.env' || path.startsWith('/etc/xpanel/runtime.env.bak.')) {
      return operation === 'read' || operation === 'write'
    }
    if (path === '/etc/xpanel/api.env') return operation === 'read'
    if (path === '/etc/xpanel/selinux-account-homes.sha256') return operation === 'read' || operation === 'write'
    // Podman runtime state of a terminated account; its units are already stopped.
    if (/^\/run\/xpanel-ctr\/[a-z][a-z0-9]{0,15}$/.test(path)) return operation === 'remove'
    if (path === CTR_REGISTRIES_DIR) return operation === 'ensure-directory'
    if (path === CTR_REGISTRIES_CONF || path === system.CONTAINER_GUARD_PATH) return operation === 'read' || operation === 'write' || operation === 'remove'
    if (path === '/etc/xpanel/cron') return operation === 'ensure-directory'
    if (/^\/etc\/xpanel\/cron\/[a-z][a-z0-9]{0,15}$/.test(path)) return operation === 'ensure-directory' || operation === 'remove'
    if (/^\/etc\/xpanel\/cron\/[a-z][a-z0-9]{0,15}\/[A-Za-z0-9_-]{1,64}\.(?:command|mail)$/.test(path)) return operation === 'read' || operation === 'write' || operation === 'remove'
    if (path === '/var/lib/xpanel/backups' || path === '/var/lib/xpanel/backups/account-workspaces'
      || /^\/var\/lib\/xpanel\/backups\/account-workspaces\/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}(?:\/[a-z][a-z0-9]{0,15})?$/.test(path)
      || path === '/run/xpanel/account-restores' || /^\/run\/xpanel\/account-restores\/[a-z][a-z0-9]{0,15}$/.test(path)) return operation === 'ensure-directory'
    if (/^\/home[1-9]?[0-9]?\/[a-z][a-z0-9]{0,15}\/\.xpanel-backup-[0-9]{8}T[0-9]{6}Z(?:-[a-f0-9]{12})?\.tar\.gz$/.test(path)
      || /^\/run\/xpanel\/account-restores\/[a-z][a-z0-9]{0,15}\/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\.tar\.(?:gz|zst)$/.test(path)) return operation === 'remove'
    if (path === '/root/.ssh' || path === '/var/lib/xpanel-agent/security') return operation === 'ensure-directory'
    if (path === '/root/.ssh/authorized_keys' || path === '/var/lib/xpanel-agent/security/root-managed-keys.json' || path === '/var/lib/xpanel-agent/security/root-key-write.json') return operation === 'read' || operation === 'write' || operation === 'remove'
    if (/^\/root\/\.ssh\/authorized_keys\.bak\.[0-9]{17}-[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/.test(path)
      || /^\/var\/lib\/xpanel-agent\/security\/root-managed-keys\.json\.bak\.[0-9]{17}-[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/.test(path)) return operation === 'read' || operation === 'write'
    if (path === '/var/lib/xpanel/mail-quarantine' || /^\/var\/lib\/xpanel\/mail-quarantine\/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}(?:\/stage)?$/.test(path)) return operation === 'ensure-directory'
    if (/^\/var\/lib\/xpanel\/mail-quarantine\/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\/stage\/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\.eml$/.test(path)) return operation === 'write' || operation === 'read' || operation === 'remove'
    if (path === '/var/lib/xpanel/acme-account' || path === '/var/lib/xpanel/acme-orders') return operation === 'ensure-directory'
    // Root's own SSL storage (WHM SSL Storage Manager): one 0700 folder of 0600 keys, requests, certificates, request files and their index.
    if (path === '/var/lib/xpanel/ssl-store') return operation === 'ensure-directory'
    if (/^\/var\/lib\/xpanel\/ssl-store\/(?:index\.json|[a-z0-9][a-z0-9_-]{0,63}\.(?:key|csr|crt)|\.req-[0-9a-f]{16}\.cnf)$/.test(path)) return operation === 'read' || operation === 'write' || operation === 'remove'
    if (path === '/var/lib/xpanel/acme-account/account-key.pem' || /^\/var\/lib\/xpanel\/acme-orders\/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\.json$/.test(path)) return operation === 'read' || operation === 'write'
    if (path === '/var/lib/xpanel-management-tls/status.json' || path === '/etc/xpanel/management-tls.json') return operation === 'read'
    if (path === '/etc/xpanel/management-access.json' || path === '/etc/xpanel/management-access.next.json') return operation === 'read' || operation === 'write' || operation === 'remove'
    if (/^\/etc\/xpanel\/management-certificates\/[a-f0-9]{64}\/fullchain\.pem$/.test(path)) return operation === 'read'
    // Account termination removes the systemd control drop-ins of its slice and logind user slice.
    // Those trees sit outside the unit search path, so admit only the exact generated slice names.
    if (/^\/(?:etc|run)\/systemd\/system\.control\/xpanel-(?:[1-9][0-9]{3}|[1-5][0-9]{4}|60000)\.slice\.d$/.test(path)) return operation === 'remove'
    if (/^\/home[1-9]?[0-9]?$/.test(path)) return operation === 'ensure-directory'
    // Rearrange an Account: the copy in progress sits beside the homes of its destination root.
    if (/^\/home[1-9]?[0-9]?\/\.xpanel-move-[a-z][a-z0-9]{0,15}$/.test(path)) return operation === 'remove'
    if (path === '/var/spool/postfix/opendkim') return operation === 'ensure-directory'
    // The firewall table a generation renders at os.paths.nftablesConf (render system/nftables.ts): Debian, then EL.
    if (path === '/etc/nftables.conf' || path === '/etc/sysconfig/nftables.conf') return operation === 'read' || operation === 'write' || operation === 'remove'
    // EL pure-ftpd certificate directory (ftp-server.ts ftpCertFile); openssl creates the certificate itself, not the executor.
    if (path === '/etc/pki/pure-ftpd') return operation === 'ensure-directory'
    // Apache CGI wrappers under each family's suexec docroot (render edge/paths.ts cgiWrapperPath): /home on Debian, /var/www on EL.
    if (/^\/(?:home|var\/www)\/xpanel-cgi(?:\/[a-z_][a-z0-9_-]{0,31})?$/.test(path)) return operation === 'ensure-directory'
    if (/^\/(?:home|var\/www)\/xpanel-cgi\/[a-z_][a-z0-9_-]{0,31}\/php[5-9]\.[0-9]{1,2}\.f?cgi$/.test(path)) return operation === 'read' || operation === 'write' || operation === 'remove'
    // Root-operator quota setup only: the exact table and its timestamped backup.
    if (path === '/etc/fstab' || /^\/etc\/fstab\.bak\.[0-9]{8}T[0-9]{6}Z$/.test(path)) return operation === 'read' || operation === 'write'
    // MySQL Root Password (db-maintenance.ts) keeps the root client file beside the root shell, as cPanel does.
    if (path === '/root/.my.cnf') return operation === 'read' || operation === 'write'
    // Manage MySQL Profiles (db-profiles.ts) owns these option files; activation replaces the admin client file.
    if (path === '/etc/xpanel/db-profiles.json' || path === '/etc/xpanel/mariadb-admin.cnf') return operation === 'read' || operation === 'write'
    if (/^\/etc\/xpanel\/db-profile-[a-z0-9][a-z0-9_-]{0,31}\.(?:cnf|pem)$/.test(path)) return operation === 'read' || operation === 'write' || operation === 'remove'
    if (path === '/root/.pgpass') return operation === 'read' || operation === 'write'
    // Tweak Settings: SQL (db-server-config.ts), database tuning, and MySQL drop-ins.
    if (path === '/etc/mysql/mariadb.conf.d/90-xpanel.cnf' || path === '/etc/my.cnf.d/90-xpanel.cnf'
      || path === '/etc/mysql/mariadb.conf.d/95-xpanel-tuning.cnf' || path === '/etc/my.cnf.d/95-xpanel-tuning.cnf'
      || path === '/etc/mysql/mariadb.conf.d/90-xpanel-mysql.cnf' || path === '/etc/my.cnf.d/90-xpanel-mysql.cnf') return operation === 'read' || operation === 'write' || operation === 'remove'
    if (path === '/etc/opendkim.conf' || path.startsWith('/etc/opendkim.conf.bak.')) {
      return operation === 'read' || operation === 'write'
    }
    if (['/etc/rspamd/local.d/logging.inc', '/etc/rspamd/local.d/actions.conf', '/etc/rspamd/local.d/greylist.conf', '/etc/rspamd/local.d/multimap.conf', '/etc/rspamd/local.d/xpanel_blocked_domains.map', '/etc/rspamd/local.d/milter_headers.conf', '/etc/rspamd/local.d/settings.conf', '/etc/rspamd/local.d/worker-normal.inc',  '/etc/spamassassin/90-xpanel.cf', '/etc/mail/spamassassin/90-xpanel.cf'].includes(path)) return operation === 'read' || operation === 'write' || operation === 'remove'
    if (path === '/etc/spamassassin/local.cf' || path === '/etc/mail/spamassassin/local.cf') return operation === 'read'
    if (SYSTEM_EXACT_TARGETS.has(path)) return true
    if (SYSTEM_CONFIG_PREFIXES.some((prefix) => path.startsWith(prefix))) return true
    if (ACCOUNT_HOME_DIR_RE.test(path)) {
      return operation === 'ensure-directory' || operation === 'remove'
    }
    if (MAIL_DOMAIN_DIR_RE.test(path)) return operation === 'ensure-directory'
    if (MAILDIR_BOX_RE.test(path)) return operation === 'remove' || operation === 'ensure-directory'
    if (MAILBOX_SIEVE_RE.test(path)) return operation === 'read' || operation === 'write' || operation === 'remove'
    if (ACCOUNT_MANAGED_WRAPPER_RE.test(path)) {
      return operation === 'read' || operation === 'write' || operation === 'remove'
    }
    return false
  }
}

export type HostTargetOperation = 'read' | 'write' | 'remove' | 'ensure-directory'

export interface TrustedHostTarget {
  path: string
  operations: readonly HostTargetOperation[]
}

const HOST_TARGET_OPERATIONS = new Set<HostTargetOperation>(['read', 'write', 'remove', 'ensure-directory'])
const HOST_ACTION_KINDS: Readonly<Record<HostAction['kind'], true>> = {
  'ensure-group': true, 'ensure-user': true, 'delete-user': true, 'ensure-dir': true,
  'remove-path': true, 'set-quota': true, 'site-quota': true, 'systemd-daemon-reload': true,
  systemd: true, 'systemd-set-property': true, exec: true, sql: true,
}

const assertTrustedTargetPath = (path: string): void => {
  if (typeof path !== 'string' || !path.isWellFormed() || /[\u0000-\u001f\u007f]/.test(path)) {
    fail('VALIDATION', 'trusted host target must be a canonical absolute local path')
  }
  const unix = posix.isAbsolute(path) && posix.normalize(path) === path && path !== '/' && !path.includes('\\') && !path.endsWith('/')
  const windows = /^[A-Za-z]:\\/.test(path) && win32.normalize(path) === path && path !== win32.parse(path).root && !path.endsWith('\\')
  if (!(process.platform === 'win32' ? windows : unix)) fail('VALIDATION', 'trusted host target must be a canonical absolute path for this host')
}

const assertMode = (mode: number): void => {
  if (!Number.isSafeInteger(mode) || mode < 0 || mode > 0o777) fail('VALIDATION', 'host target mode must be in 0000..0777')
}

const assertOwnership = (owner: string | undefined, group: string | undefined): void => {
  if (owner === undefined && group === undefined) return
  if (typeof owner !== 'string' || owner.length === 0 || typeof group !== 'string' || group.length === 0) {
    return fail('VALIDATION', 'host target ownership requires both owner and group')
  }
  assertValidCommandArgv(['/usr/bin/id', '-u', '--', owner])
  assertValidCommandArgv(['/usr/bin/getent', '--', 'group', group])
  if (process.platform !== 'linux') fail('PRECONDITION_FAILED', 'host ownership operations require native Linux')
}

const DEFAULT_TIMEOUT_MS = 30_000
const DEFAULT_MAX_OUTPUT_BYTES = 2 * 1024 * 1024

const execArgv = (
  argv: string[],
  opts: { timeoutMs?: number; maxBuffer?: number; skipSafeArgv?: boolean } = {},
): Promise<ConfigTestResult> => {
  if (!opts.skipSafeArgv) {
    try {
      assertValidCommandArgv(argv)
    } catch (error) {
      // Bounded operator diagnostic: name the refused argv slot and its value preview, never env or files.
      const detail = (error as { detail?: Record<string, unknown> }).detail
      console.error('xpanel-agent unsafe argv:', JSON.stringify({ argv0: argv[0] ?? null,
        index: typeof detail?.index === 'number' ? detail.index : null,
        value: typeof detail?.value === 'string' ? detail.value.slice(0, 160) : null,
        argvLength: argv.length }).slice(0, 400))
      throw error
    }
  }
  const [cmd, ...args] = argv
  if (!cmd) return fail('VALIDATION', 'argv must not be empty')
  return new Promise((resolve) => {
    execFile(
      cmd,
      args,
      {
        timeout: opts.timeoutMs ?? DEFAULT_TIMEOUT_MS,
        maxBuffer: opts.maxBuffer ?? DEFAULT_MAX_OUTPUT_BYTES,
        windowsHide: true,
        // Only the finite quota observation grammar has an English-output parser. Do not change other commands or daemon state.
        ...(isReadonlyQuotaObservation(argv) ? { env: { ...process.env, LANG: 'C', LC_ALL: 'C' } } : {}),
      },
      (err, stdout, stderr) => {
        if (!err) {
          resolve({ ok: true, code: 0, stdout: String(stdout), stderr: String(stderr) })
          return
        }
        const code = typeof err.code === 'number' ? err.code : 1
        // A process that ran and exited keeps its own stderr: some tools exit non-zero by design
        // (quotaon --print-state exits 1 while quota is on). Only spawn failures and kills report execFile's message.
        const exited = typeof err.code === 'number' && !err.killed && !err.signal
        resolve({
          ok: false,
          code,
          stdout: String(stdout ?? ''),
          stderr: String(exited ? stderr ?? '' : stderr || err.message),
        })
      },
    )
  })
}

/**
 * Real Linux host executor using atomic file writes and argv-only child processes.
 */
export class LinuxHostExecutor implements AgentExecutor {
  private readonly timeoutMs: number
  private readonly maxOutputBytes: number
  private readonly sqlRunner: ((engine: 'mariadb' | 'postgresql', statements: string[]) => Promise<void>) | undefined
  private readonly trustedHostTargets = new Map<string, ReadonlySet<HostTargetOperation>>()
  private readonly trustedHostTargetMatcher: ((path: string, operation: HostTargetOperation) => boolean) | undefined

  constructor(opts: LinuxExecutorOptions = {}) {
    this.timeoutMs = opts.timeoutMs ?? DEFAULT_TIMEOUT_MS
    this.maxOutputBytes = opts.maxOutputBytes ?? DEFAULT_MAX_OUTPUT_BYTES
    this.sqlRunner = opts.sqlRunner
    this.trustedHostTargetMatcher = opts.trustedHostTargetMatcher
    if (opts.sqlRunner !== undefined && typeof opts.sqlRunner !== 'function') {
      fail('VALIDATION', 'SQL runner must be a function')
    }
    for (const target of opts.trustedHostTargets ?? []) {
      assertTrustedTargetPath(target.path)
      if (this.trustedHostTargets.has(target.path) || !Array.isArray(target.operations) || target.operations.length === 0 ||
          target.operations.some((operation) => !HOST_TARGET_OPERATIONS.has(operation))) {
        fail('VALIDATION', 'trusted host target capabilities must be explicit and unique')
      }
      this.trustedHostTargets.set(target.path, new Set(target.operations))
    }
  }

  private authorizeCommand<T>(argv: string[], work: () => Promise<T>): Promise<T> {
    const binary = argv[0], verb = argv[1]
    const observation = binary === '/usr/bin/getent' && (verb === 'passwd' || verb === 'group') && argv.length === 3
      || binary === '/usr/bin/id' && (verb === '-u' || verb === '-g') && (argv.length === 3 || argv.length === 4 && argv[2] === '--')
      || binary === '/usr/bin/systemctl' && (verb === 'show' || verb === 'is-active' || verb === 'cat' || verb === 'list-units' || verb === 'list-unit-files')
      || binary === '/usr/sbin/repquota' && verb === '-u' && argv.length === 3
      || isReadonlyQuotaObservation(argv)
    if (!observation) return authorizedHostEffect(this, work)
    return (async () => { await assertHostEffectAuthority(this); const result = await work(); await assertHostEffectAuthority(this); return result })()
  }

  private runQuotaCommand(argv: string[]): Promise<ConfigTestResult> {
    assertValidCommandArgv(argv)
    const command = [...argv]
    Object.freeze(command)
    // quotaon --print-state deliberately exits 1 when user accounting is active.
    // Keep its real stderr separate from execFile's generic nonzero-exit message.
    return this.authorizeCommand(command, () => new Promise<ConfigTestResult>(resolve => execFile('/usr/bin/env', ['LC_ALL=C', ...command], {
      timeout: this.timeoutMs, maxBuffer: this.maxOutputBytes, windowsHide: true,
    }, (error, stdout, stderr) => {
      const code = error?.killed || error?.signal ? 124 : !error ? 0 : typeof error.code === 'number' ? error.code : 127
      resolve({ ok: code === 0, code, stdout: String(stdout ?? ''), stderr: String(stderr ?? '') })
    })))
  }

  private executeArgv(argv: string[], options?: Parameters<typeof execArgv>[1]): Promise<ConfigTestResult> {
    const command = [...argv]
    Object.freeze(command)
    const settings = options ? Object.freeze({ ...options }) : undefined
    return this.authorizeCommand(command, () => execArgv(command, settings))
  }

  private requireHostTarget(path: string, operation: HostTargetOperation): void {
    assertTrustedTargetPath(path)
    if (!this.trustedHostTargets.get(path)?.has(operation) && !this.trustedHostTargetMatcher?.(path, operation)) {
      fail('PRECONDITION_FAILED', 'a reviewed exact host target capability is required; tenant I/O requires its confined runner', { operation, path })
    }
  }

  async preflight(plan: HostExecutionPlan): Promise<void> {
    await assertHostEffectAuthority(this)
    const actions = [...plan.preActions, ...plan.postActions]
    if (hasHostEffectAuthority(this) && actions.some(action => action.kind === 'remove-path' && MAILDIR_BOX_RE.test(action.path))) {
      return fail('PRECONDITION_FAILED', 'mailbox tree retirement requires a separate reviewed reconciliation', { stateChanged: false })
    }
    if (actions.some((action) => !action || typeof action !== 'object' || !Object.hasOwn(HOST_ACTION_KINDS, action.kind))) {
      fail('VALIDATION', 'unknown host action in execution plan')
    }
    if (!this.sqlRunner && actions.some((action) => action.kind === 'sql')) {
      fail('PRECONDITION_FAILED', 'SQL execution requires a configured runner')
    }
    for (const file of plan.files) {
      this.requireHostTarget(file.path, 'read')
      this.requireHostTarget(file.path, 'write')
      this.requireHostTarget(file.path, 'remove')
      assertMode(file.mode)
      assertOwnership(file.owner, file.group)
      if (typeof file.content !== 'string') fail('VALIDATION', 'rendered host file content must be a string')
    }
    for (const action of actions) {
      if (action.kind === 'ensure-dir') {
        this.requireHostTarget(action.path, 'ensure-directory')
        assertMode(action.mode)
        assertOwnership(action.owner, action.group)
      } else if (action.kind === 'remove-path') {
        this.requireHostTarget(action.path, 'remove')
      }
    }
    if (process.platform !== 'linux' && actions.some((action) => action.kind !== 'sql')) {
      fail('PRECONDITION_FAILED', 'host system actions require native Linux')
    }
  }

  private async resolveOwnership(owner: string | undefined, group: string | undefined): Promise<{ uid: number; gid: number } | undefined> {
    assertOwnership(owner, group)
    if (owner === undefined || group === undefined) return undefined
    const parseId = (value: string): number => {
      if (!/^[0-9]+$/.test(value)) return fail('CONFIG_TEST_FAILED', 'host ownership lookup returned an invalid identifier')
      const id = Number(value)
      if (!Number.isSafeInteger(id) || id < 0 || id >= 0xffff_ffff) return fail('CONFIG_TEST_FAILED', 'host ownership identifier is out of range')
      return id
    }
    const lookup = async (argv: string[]): Promise<ConfigTestResult> => {
      const result = await execArgv(argv, { timeoutMs: this.timeoutMs, maxBuffer: this.maxOutputBytes })
      if (!result.ok) fail('CONFIG_TEST_FAILED', 'host target ownership could not be resolved')
      return result
    }
    const uid = /^[0-9]+$/.test(owner) ? parseId(owner) : parseId((await lookup(['/usr/bin/id', '-u', '--', owner])).stdout.trim())
    const groupRow = /^[0-9]+$/.test(group) ? undefined : (await lookup(['/usr/bin/getent', '--', 'group', group])).stdout.trim()
    const fields = groupRow?.split(':')
    if (fields && fields.length !== 4) fail('CONFIG_TEST_FAILED', 'host group lookup returned an invalid record')
    const gid = parseId(groupRow === undefined ? group : fields?.[2] ?? '')
    return { uid, gid }
  }

  /**
   * Creates a systemd drop-in directory (for example user-<uid>.slice.d) before the
   * atomic publish. The directory must already be an allowed ensure-directory target.
   */
  private async ensureSystemdDropInDir(dir: string): Promise<void> {
    this.requireHostTarget(dir, 'ensure-directory')
    await withPinnedHostTargetParent(dir, async target => {
      try {
        await authorizedHostEffect(this, () => mkdir(target, { mode: 0o755 }))
      } catch (error) {
        if ((error as NodeJS.ErrnoException).code !== 'EEXIST') throw error
      }
      await withOwnedHostFileHandle(await open(target, constants.O_RDONLY | constants.O_DIRECTORY | (constants.O_NOFOLLOW ?? 0)), async directory => {
        await directory.chmod(0o755)
      })
    })
  }

  /**
   * Publishes one file by writing a sibling temp, fsyncing it, and renaming it onto
   * the destination. A vanished temp under a drop-in directory is success when the
   * destination already has the intended bytes.
   */
  private async publishAtomicFile(
    file: RenderedFile,
    ownership: { uid: number; gid: number } | undefined,
    target: string,
  ): Promise<void> {
    const dir = dirname(file.path)
    const tmp = join(dirname(target), `.${randomUUID()}.tmp`)
    let published = false
    try {
      await authorizedHostEffect(this, async () => withOwnedHostFileHandle(await open(tmp, constants.O_WRONLY | constants.O_CREAT | constants.O_EXCL | (constants.O_NOFOLLOW ?? 0), 0o600), async fh => {
        const metadata = await fh.stat()
        if (!metadata.isFile() || metadata.nlink !== 1) fail('PRECONDITION_FAILED', 'managed temporary content must be a regular file without hard links')
        await fh.writeFile(file.content, 'utf8')
        if (ownership) await fh.chown(ownership.uid, ownership.gid)
        await fh.chmod(file.mode)
        await fh.sync()
      }))
      await authorizedHostEffect(this, () => rename(tmp, target))
      published = true
    } catch (err) {
      if (isEnoent(err) && SYSTEMD_DROPIN_DIR_RE.test(dir)) {
        try {
          const current = await this.readFile(file.path)
          if (current === file.content) {
            published = true
            await rm(tmp, { force: true })
            return
          }
        } catch {
          // The destination was not readable; the original missing-temp error stands.
        }
      }
      throw err
    } finally {
      if (!published) await rm(tmp, { force: true })
    }
  }

  async writeFile(file: RenderedFile): Promise<void> {
    await assertHostEffectAuthority(this)
    this.requireHostTarget(file.path, 'write')
    assertMode(file.mode)
    if (typeof file.content !== 'string') fail('VALIDATION', 'rendered host file content must be a string')
    const ownership = await this.resolveOwnership(file.owner, file.group)
    const dir = dirname(file.path)
    const dropIn = SYSTEMD_DROPIN_DIR_RE.test(dir)
    if (dropIn) await this.ensureSystemdDropInDir(dir)
    try {
      await withPinnedHostTargetParent(file.path, target => this.publishAtomicFile(file, ownership, target))
    } catch (err) {
      if (!dropIn || !isEnoent(err)) throw err
      await this.ensureSystemdDropInDir(dir)
      await withPinnedHostTargetParent(file.path, target => this.publishAtomicFile(file, ownership, target))
    }
  }

  async readFile(path: string): Promise<string | null> {
    this.requireHostTarget(path, 'read')
    try {
      const read = async (target: string): Promise<string> => {
        return withOwnedHostFileHandle(await open(target, constants.O_RDONLY | (constants.O_NOFOLLOW ?? 0) | (constants.O_NONBLOCK ?? 0)), async fh => {
          const metadata = await fh.stat()
          if (!metadata.isFile() || (!isHostMeasurementRead(path) && metadata.nlink !== 1)) fail('PRECONDITION_FAILED', 'managed host content must be a regular file without hard links')
          return await fh.readFile('utf8')
        })
      }
      return isHostMeasurementRead(path) ? await read(path) : await withPinnedHostTargetParent(path, read)
    } catch (err) {
      if ((err as NodeJS.ErrnoException).code === 'ENOENT') return null
      throw err
    }
  }

  async removePath(path: string): Promise<void> {
    await assertHostEffectAuthority(this)
    this.requireHostTarget(path, 'remove')
    try {
      await withPinnedHostTargetParent(path, async target => {
        if (MAILDIR_BOX_RE.test(path)) {
          if (hasHostEffectAuthority(this)) return fail('PRECONDITION_FAILED', 'mailbox tree retirement requires a separate reviewed reconciliation', { stateChanged: false })
          await removePinnedHostTree(target)
          return
        }
        try {
          await authorizedHostEffect(this, () => unlink(target))
        } catch (error) {
          const code = (error as NodeJS.ErrnoException).code
          if (code === 'ENOENT') return
          if (code !== 'EISDIR' && code !== 'EPERM') throw error
          try {
            await authorizedHostEffect(this, () => rmdir(target))
          } catch (rmdirError) {
            // systemd writes its set-property drop-ins under these exact slice-control directories, so
            // the generated directory is not empty when the account is retired. Only that reviewed
            // generated path may be removed as a tree; the host-target matcher already admitted it.
            const treeRemovalAllowed = (rmdirError as NodeJS.ErrnoException).code === 'ENOTEMPTY' && (isSliceControlDirPath(path) || isGeneratedAccountTreePath(path))
            if (!treeRemovalAllowed) throw rmdirError
            await removePinnedHostTree(target)
          }
        }
      })
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code === 'ENOENT') return
      // The descriptor-anchored target is opaque in errors; keep the reviewed logical path for the journal.
      const cause = error instanceof Error ? error.message : String(error)
      fail('CONFIG_TEST_FAILED', `managed removal failed for ${path}: ${cause}`.slice(0, 600))
    }
  }

  /** Absence is positive ENOENT evidence, never a failed subprocess predicate. */
  async probeRemovalTarget(path: string): Promise<'present' | 'absent' | 'unknown'> {
    this.requireHostTarget(path, 'remove')
    try {
      await lstat(path)
      return 'present'
    } catch (error) {
      return (error as NodeJS.ErrnoException).code === 'ENOENT' ? 'absent' : 'unknown'
    }
  }

  runTest(test: ConfigTest): Promise<ConfigTestResult> {
    return this.executeArgv(test.argv, { timeoutMs: this.timeoutMs, maxBuffer: this.maxOutputBytes })
  }

  runCommand(argv: string[]): Promise<ConfigTestResult> {
    return this.executeArgv(argv, { timeoutMs: this.timeoutMs, maxBuffer: this.maxOutputBytes })
  }

  async runAction(action: HostAction): Promise<void> {
    await assertHostEffectAuthority(this)
    switch (action.kind) {
      case 'ensure-group': {
        const res = await this.executeArgv(['/usr/sbin/groupadd', '-f', '-g', String(action.gid), action.name])
        if (!res.ok) fail('CONFIG_TEST_FAILED', `groupadd ${action.name} failed: ${res.stderr}`)
        return
      }
      case 'ensure-user': {
        const check = await this.executeArgv(['/usr/bin/id', '-u', action.name])
        if (!check.ok) {
          const add = await this.executeArgv([
            '/usr/sbin/useradd',
            '-u',
            String(action.uid),
            '-g',
            String(action.gid),
            '-d',
            action.home,
            '-s',
            action.shell,
            '-M',
            action.name,
          ])
          if (!add.ok) fail('CONFIG_TEST_FAILED', `useradd ${action.name} failed: ${add.stderr}`)
        } else {
          const mod = await this.executeArgv(['/usr/sbin/usermod', '-s', action.shell, '-d', action.home, action.name])
          if (!mod.ok) fail('CONFIG_TEST_FAILED', `usermod ${action.name} failed: ${mod.stderr}`)
        }
        return
      }
      case 'delete-user': {
        // Retire the home with the identity here so a subsequent reviewed home removal is idempotent.
        const res = await this.executeArgv(['/usr/sbin/userdel', '-r', '--', action.name])
        if (!res.ok && !res.stderr.includes('does not exist')) {
          fail('CONFIG_TEST_FAILED', `userdel ${action.name} failed: ${res.stderr}`)
        }
        return
      }
      case 'ensure-dir': {
        this.requireHostTarget(action.path, 'ensure-directory')
        assertMode(action.mode)
        const ownership = await this.resolveOwnership(action.owner, action.group)
        await withPinnedHostTargetParent(action.path, async target => {
          try {
            await authorizedHostEffect(this, () => mkdir(target, { mode: action.mode }))
          } catch (error) {
            if ((error as NodeJS.ErrnoException).code !== 'EEXIST') throw error
          }
          await withOwnedHostFileHandle(await open(target, constants.O_RDONLY | constants.O_DIRECTORY | constants.O_NOFOLLOW), async directory => {
            if (ownership) await authorizedHostEffect(this, () => directory.chown(ownership.uid, ownership.gid))
            await authorizedHostEffect(this, () => directory.chmod(action.mode))
          })
        })
        return
      }
      case 'remove-path':
        await this.removePath(action.path)
        return
      case 'site-quota':
        await applySiteQuota(argv => this.runQuotaCommand(argv), action)
        return
      case 'set-quota': {
        await applyObservedUserQuota(argv => this.runQuotaCommand(argv), action)
        return
      }
      case 'systemd-daemon-reload': {
        const res = await this.executeArgv(['/usr/bin/systemctl', 'daemon-reload'])
        if (!res.ok) fail('CONFIG_TEST_FAILED', `systemctl daemon-reload failed: ${res.stderr}`)
        return
      }
      case 'systemd': {
        const res = await this.executeArgv(['/usr/bin/systemctl', action.verb, action.unit])
        if (!res.ok && action.verb !== 'stop' && action.verb !== 'disable') {
          fail('CONFIG_TEST_FAILED', `systemctl ${action.verb} ${action.unit} failed: ${res.stderr}`)
        }
        return
      }
      case 'systemd-set-property': {
        assertValidCommandArgv(['/usr/bin/systemctl', 'set-property', action.unit])
        const pairs = Object.entries(action.properties).map(([k, v]) => {
          const pair = `${k}=${v}`
          // systemd accepts device paths (including /dev/block/<major>:<minor>) and comma-separated
          // CPU lists in these properties; rejecting them stranded valid IO/CPU limits.
          if (!/^[A-Za-z][A-Za-z0-9]*=[A-Za-z0-9%/._ :,+-]*$/.test(pair)) {
            fail('VALIDATION', 'unsafe systemd property assignment')
          }
          return pair
        })
        const res = await this.executeArgv(['/usr/bin/systemctl', 'set-property', action.unit, ...pairs], { skipSafeArgv: true })
        if (!res.ok) fail('CONFIG_TEST_FAILED', `systemctl set-property ${action.unit} failed: ${res.stderr}`)
        return
      }
      case 'exec': {
        const argv = action.runAsUser ? ['/usr/sbin/runuser', '-u', action.runAsUser, '--', ...action.argv] : action.argv
        const res = await this.executeArgv(argv)
        if (!res.ok) fail('CONFIG_TEST_FAILED', `exec ${action.argv[0]} failed: ${res.stderr}`)
        return
      }
      case 'sql': {
        if (!this.sqlRunner) return fail('PRECONDITION_FAILED', 'SQL execution requires a configured runner')
        await authorizedHostEffect(this, () => this.sqlRunner!(action.engine, [...action.statements]))
        return
      }
      default:
        return fail('VALIDATION', 'unknown host action')
    }
  }

  async readSliceMetrics(uid: number): Promise<AccountSliceMetrics | null> {
    if (!Number.isSafeInteger(uid) || uid <= 0 || uid >= 0xffff_ffff) fail('VALIDATION', 'account cgroup metrics require a valid non-root UID')
    const candidates = [
      `/sys/fs/cgroup/xpanel.slice/xpanel-${uid}.slice`,
      `/sys/fs/cgroup/xpanel-${uid}.slice`,
    ]
    let base: string | null = null
    for (const candidate of candidates) {
      try {
        await stat(`${candidate}/memory.current`)
        base = candidate
        break
      } catch (error) {
        if ((error as NodeJS.ErrnoException).code === 'ENOENT') continue
        throw error
      }
    }
    if (!base) return null
    const readText = async (name: string): Promise<string | null> => {
      try {
        return await readFile(`${base}/${name}`, 'utf8')
      } catch (error) {
        if ((error as NodeJS.ErrnoException).code === 'ENOENT') return null
        throw error
      }
    }
    const [cpuStat, memCur, ioStat, pidsCur, ioMax, memoryMax, pidsMax, cpuMax] = await Promise.all([
      readText('cpu.stat'),
      readText('memory.current'),
      readText('io.stat'),
      readText('pids.current'),
      readText('io.max'),
      readText('memory.max'),
      readText('pids.max'),
      readText('cpu.max'),
    ])
    if (cpuStat === null || memCur === null || pidsCur === null) return null
    const cpuMatch = /^usage_usec\s+(\d+)/m.exec(cpuStat)
    let ioReadBytes = 0
    let ioWriteBytes = 0
    for (const line of (ioStat ?? '').split('\n')) {
      const r = /\brbytes=(\d+)/.exec(line)
      const w = /\bwbytes=(\d+)/.exec(line)
      if (r) ioReadBytes += Number(r[1])
      if (w) ioWriteBytes += Number(w[1])
    }
    return {
      uid,
      cpuUsageUsec: cpuMatch ? Number(cpuMatch[1]) : 0,
      memoryCurrentBytes: Number(memCur.trim()) || 0,
      ioReadBytes,
      ioWriteBytes,
      pidsCurrent: Number(pidsCur.trim()) || 0,
      ioMax,
      memoryMax,
      pidsMax,
      cpuMax,
    }
  }
}
