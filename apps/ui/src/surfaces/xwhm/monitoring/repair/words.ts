import { formatBytes, formatNumber, isolate } from '../../../../lib/formatters.ts'
import { useI18n } from '../../../../lib/i18n.tsx'
import '../messages.ts'
import { leading, numberOf, sumOf, textOf, type AreaId, type AreaView, type Past, type Row, type Step } from './repair.ts'

/** Where a person goes on when the server cannot repair something by itself. */
export interface Help {
  readonly to: string
  readonly label: string
}

/** The words for what the repair center tells in codes and numbers. */
export function useRepairWords() {
  const { t, locale } = useI18n()
  const size = (bytes: number | undefined) => isolate(formatBytes(bytes ?? 0, locale), locale)
  const own = (value: string) => isolate(value, locale)

  const areas: Readonly<Record<AreaId, string>> = {
    databases: t('xwhmMonitoring.repairCenter.databases'), packages: t('xwhmMonitoring.repairCenter.packages'),
    folders: t('xwhmMonitoring.repairCenter.folders'), dns: t('xwhmMonitoring.repairCenter.dns'), space: t('xwhmMonitoring.repairCenter.space'),
    panel: t('xwhmMonitoring.repairCenter.panel'), sites: t('xwhmMonitoring.repairCenter.sites'), mail: t('xwhmMonitoring.repairCenter.mail'),
  }
  const logs: Readonly<Record<string, string>> = {
    web: t('xwhmMonitoring.repairCenter.logsWeb'), mail: t('xwhmMonitoring.repairCenter.logsMail'), system: t('xwhmMonitoring.repairCenter.logsSystem'),
    site: t('xwhmMonitoring.repairCenter.logsSite'), journal: t('xwhmMonitoring.repairCenter.logsJournal'),
  }

  /** The two lines of an area in which something was found: how much, and why it matters. */
  const found = (step: Step, same: readonly Step[], area: AreaView): readonly [string, string] => {
    const many = same.length
    switch (step.kind) {
      case 'service-start':
      case 'service-port': return [
        many > 1 ? t('xwhmMonitoring.repairCenter.servicesStopped', { count: many }) : t('xwhmMonitoring.repairCenter.serviceStopped', { name: own(step.what) }),
        step.kind === 'service-port' ? t('xwhmMonitoring.repairCenter.portIsHeld') : t('xwhmMonitoring.repairCenter.shouldRun'),
      ]
      case 'table-repair': return [t('xwhmMonitoring.repairCenter.tablesDamaged', { count: many }), t('xwhmMonitoring.repairCenter.websitesMayNotSave')]
      case 'table-restore': return [t('xwhmMonitoring.repairCenter.tablesDamaged', { count: many }), t('xwhmMonitoring.repairCenter.onlyBackupHelps')]
      case 'updates-security':
      case 'updates-other': {
        const urgent = same.find(one => one.kind === 'updates-security')?.count ?? 0
        return [
          t('xwhmMonitoring.repairCenter.updatesWait', { count: sumOf(same, 'count') }),
          urgent > 0 ? t('xwhmMonitoring.repairCenter.updatesUrgent', { count: urgent }) : t('xwhmMonitoring.repairCenter.noneUrgent'),
        ]
      }
      case 'files-owner':
      case 'files-open': return [
        t('xwhmMonitoring.repairCenter.filesWrong', { count: sumOf(same, 'count') }),
        t('xwhmMonitoring.repairCenter.inAccounts', { count: new Set(same.map(one => one.what)).size }),
      ]
      case 'zone-silent': return [t('xwhmMonitoring.repairCenter.zonesSilent', { count: many }), t('xwhmMonitoring.repairCenter.noAnswer')]
      case 'record-gone': return [t('xwhmMonitoring.repairCenter.recordsGone', { count: many }), t('xwhmMonitoring.repairCenter.leadNowhere')]
      case 'config-test': return [t('xwhmMonitoring.repairCenter.settingsRefused'), t('xwhmMonitoring.repairCenter.cannotRead', { name: own(step.what) })]
      case 'config-file': return [t('xwhmMonitoring.repairCenter.filesChanged', { count: many }), t('xwhmMonitoring.repairCenter.outsidePanel')]
      case 'release-files': return [t('xwhmMonitoring.repairCenter.filesChanged', { count: step.count ?? 0 }), t('xwhmMonitoring.repairCenter.ofThePanel')]
      case 'site-silent': return [t('xwhmMonitoring.repairCenter.websitesSilent', { count: many }), t('xwhmMonitoring.repairCenter.noAnswer')]
      case 'php-pool': return [t('xwhmMonitoring.repairCenter.phpStopped'), t('xwhmMonitoring.repairCenter.inAccounts', { count: many })]
      case 'certificate': return [
        t('xwhmMonitoring.repairCenter.certificatesEnd', { count: many }),
        step.need === 'now' ? t('xwhmMonitoring.repairCenter.visitorsWarned') : t('xwhmMonitoring.repairCenter.endSoon'),
      ]
      case 'mail-waiting': return [t('xwhmMonitoring.repairCenter.messagesWait', { count: step.count ?? 0 }), t('xwhmMonitoring.repairCenter.waitToGoOut')]
    }
    if (step.kind.startsWith('packages-')) return [t('xwhmMonitoring.repairCenter.stoppedHalfway'), t('xwhmMonitoring.repairCenter.updatesWaitForIt')]
    return [size(sumOf(area.steps, 'bytes')), t('xwhmMonitoring.repairCenter.canBeFreed')]
  }

  /** The two lines of an area in which nothing was found. */
  const healthy = ({ id, facts }: AreaView): readonly [string, string] => {
    const well = t('xwhmMonitoring.repairCenter.healthy')
    const unused = t('xwhmMonitoring.repairCenter.notUsed')
    switch (id) {
      case 'databases': {
        const tables = numberOf(facts, 'checked')
        return tables === null ? [unused, t('xwhmMonitoring.repairCenter.noDatabaseServer')] : [well, t('xwhmMonitoring.repairCenter.tablesChecked', { count: tables })]
      }
      case 'packages': return facts?.updatesRead === false
        ? [t('xwhmMonitoring.repairCenter.notKnown'), t('xwhmMonitoring.repairCenter.sourcesSilent')]
        : [t('xwhmMonitoring.repairCenter.upToDate'), facts?.restart === true ? t('xwhmMonitoring.repairCenter.restartDue') : t('xwhmMonitoring.repairCenter.nothingWaits')]
      case 'folders': return [well, t('xwhmMonitoring.repairCenter.accountsChecked', { count: numberOf(facts, 'checked') ?? 0 })]
      case 'dns': {
        const zones = numberOf(facts, 'zones') ?? 0
        return zones ? [well, t('xwhmMonitoring.repairCenter.zonesAnswer', { count: zones })] : [unused, t('xwhmMonitoring.repairCenter.noZones')]
      }
      case 'space': return [t('xwhmMonitoring.repairCenter.tidy'), t('xwhmMonitoring.repairCenter.sizeFree', { size: size((numberOf(facts, 'total') ?? 0) - (numberOf(facts, 'used') ?? 0)) })]
      case 'panel': return [t('xwhmMonitoring.repairCenter.intact'), t('xwhmMonitoring.repairCenter.filesIntact')]
      case 'sites': {
        const sites = numberOf(facts, 'sites') ?? 0
        return sites
          ? [t('xwhmMonitoring.repairCenter.allAnswer'), `${t('xwhmMonitoring.repairCenter.websites', { count: sites })} · ${t('xwhmMonitoring.repairCenter.certificates', { count: numberOf(facts, 'certificates') ?? 0 })}`]
          : [unused, t('xwhmMonitoring.repairCenter.noWebsites')]
      }
      case 'mail': return numberOf(facts, 'waiting') === null
        ? [unused, t('xwhmMonitoring.repairCenter.noMailServer')] : [well, t('xwhmMonitoring.repairCenter.noMailWaits')]
    }
  }

  const summary = (area: AreaView): readonly [string, string] => {
    if (area.checkedAt === null) return [t('xwhmMonitoring.repairCenter.notChecked'), t('xwhmMonitoring.repairCenter.notCheckedHint')]
    if (area.failed) return [t('xwhmMonitoring.repairCenter.notKnown'), t('xwhmMonitoring.repairCenter.notReadable')]
    const lead = leading(area)
    return lead ? found(lead.step, lead.same, area) : healthy(area)
  }

  const title = ({ kind, what, facts }: Pick<Step, 'kind' | 'what' | 'facts'>): string => {
    switch (kind) {
      case 'service-start': return t('xwhmMonitoring.repairCenter.startService', { name: own(what) })
      case 'service-port': return t('xwhmMonitoring.repairCenter.serviceCannotStart', { name: own(what) })
      case 'table-repair': return t('xwhmMonitoring.repairCenter.repairTable')
      case 'table-restore': return t('xwhmMonitoring.repairCenter.tableUnreadable')
      case 'updates-security': return t('xwhmMonitoring.repairCenter.securityUpdates')
      case 'updates-other': return t('xwhmMonitoring.repairCenter.otherUpdates')
      case 'files-owner': return t('xwhmMonitoring.repairCenter.giveFilesBack')
      case 'files-open': return t('xwhmMonitoring.repairCenter.closeOpenFiles')
      case 'zone-silent': return t('xwhmMonitoring.repairCenter.loadZone')
      case 'record-gone': return t('xwhmMonitoring.repairCenter.removeRecord')
      case 'logs': return logs[what] ?? what
      case 'package-cache': return t('xwhmMonitoring.repairCenter.packageCache')
      case 'kernels': return t('xwhmMonitoring.repairCenter.oldKernels')
      case 'trash': return t('xwhmMonitoring.repairCenter.customersTrash')
      case 'archive': return t('xwhmMonitoring.repairCenter.forgottenArchive')
      case 'config-file': return t('xwhmMonitoring.repairCenter.writeSettings')
      case 'config-test': return t('xwhmMonitoring.repairCenter.refusesSettings', { name: own(what) })
      case 'release-files': return t('xwhmMonitoring.repairCenter.panelFilesChanged')
      case 'site-silent': return t('xwhmMonitoring.repairCenter.websiteSilent')
      case 'php-pool': return t('xwhmMonitoring.repairCenter.startPhp', { version: own(textOf(facts, 'version') ?? '') })
      case 'certificate': return t('xwhmMonitoring.repairCenter.renewCertificate')
      case 'mail-waiting': return t('xwhmMonitoring.repairCenter.sendWaiting')
      default: return t('xwhmMonitoring.repairCenter.repairPackages')
    }
  }

  /** What a line is done to, as it is written on the server. */
  const target = (row: Row): string | null => {
    switch (row.kind) {
      case 'service-start': case 'service-port': case 'logs': case 'package-cache': case 'mail-waiting': case 'config-test': return null
      case 'php-pool': return textOf(row.facts, 'user')
      case 'files-owner': case 'files-open': return [row.what, row.names?.[0]].filter(Boolean).join('/')
      case 'updates-security': case 'updates-other': case 'kernels': case 'trash': case 'release-files': return row.names?.slice(0, 3).join(', ') || null
    }
    return row.what || row.names?.join(', ') || null
  }

  const note = (row: Row): string => {
    const { kind, what, facts } = row
    switch (kind) {
      case 'service-start': return t('xwhmMonitoring.repairCenter.stoppedNow')
      case 'service-port': return t('xwhmMonitoring.repairCenter.heldBy', { name: own(textOf(facts, 'holder') ?? '') })
      case 'table-repair': return t('xwhmMonitoring.repairCenter.copyFirst')
      case 'table-restore': return t('xwhmMonitoring.repairCenter.restoreTable')
      case 'updates-security': case 'updates-other':
        return row.can ? t('xwhmMonitoring.repairCenter.servicesRestart') : t('xwhmMonitoring.repairCenter.afterPackages')
      case 'files-owner': return row.undo ? t('xwhmMonitoring.repairCenter.ownerBecomes', { name: own(what) }) : t('xwhmMonitoring.repairCenter.tooManyToUndo')
      case 'files-open': return row.undo ? t('xwhmMonitoring.repairCenter.onlyOwnerChanges') : t('xwhmMonitoring.repairCenter.tooManyToUndo')
      case 'zone-silent': return t('xwhmMonitoring.repairCenter.zoneOld')
      case 'record-gone': return t('xwhmMonitoring.repairCenter.recordKept')
      case 'logs': return what === 'journal' ? t('xwhmMonitoring.repairCenter.newestStays')
        : what === 'site' ? t('xwhmMonitoring.repairCenter.emptiedInUse') : t('xwhmMonitoring.repairCenter.oldFiles', { count: row.count ?? 0 })
      case 'package-cache': return t('xwhmMonitoring.repairCenter.loadedAgain')
      case 'kernels': return t('xwhmMonitoring.repairCenter.newestKernelStays')
      case 'trash': return t('xwhmMonitoring.repairCenter.trashIn', { count: row.count ?? 0 })
      case 'archive': return t('xwhmMonitoring.repairCenter.goesToTrash', { name: own(textOf(facts, 'account') ?? '') })
      case 'config-file': return t('xwhmMonitoring.repairCenter.presentKept')
      case 'config-test': return t('xwhmMonitoring.repairCenter.ownTestFailed')
      case 'release-files': return t('xwhmMonitoring.repairCenter.updateBringsBack')
      case 'site-silent': {
        const status = numberOf(facts, 'status')
        return status === null ? t('xwhmMonitoring.repairCenter.noAnswerAtAll') : t('xwhmMonitoring.repairCenter.answersWith', { status: own(String(status)) })
      }
      case 'php-pool': return t('xwhmMonitoring.repairCenter.errorUntilThen')
      case 'certificate': {
        const days = numberOf(facts, 'daysLeft') ?? 0
        return !row.can ? t('xwhmMonitoring.repairCenter.starName') : days < 0 ? t('xwhmMonitoring.repairCenter.ended') : t('xwhmMonitoring.repairCenter.endsIn', { count: days })
      }
      case 'mail-waiting': return t('xwhmMonitoring.repairCenter.triesAgain')
      default: return !row.can ? t('xwhmMonitoring.repairCenter.needsYourHand')
        : row.names?.length ? t('xwhmMonitoring.repairCenter.removesPackages') : t('xwhmMonitoring.repairCenter.finishesHalfway')
    }
  }

  const help = (row: Row): Help | null => {
    if (row.can) return null
    switch (row.kind) {
      case 'service-port': return { to: '/whm/monitoring/processes', label: t('xwhmMonitoring.repairCenter.openProcesses') }
      case 'table-restore': return { to: '/whm/backups/files', label: t('xwhmMonitoring.repairCenter.openRestore') }
      case 'config-test': return { to: '/whm/monitoring/logs', label: t('xwhmMonitoring.repairCenter.openLogs') }
      case 'release-files': return { to: '/whm/server/upgrade', label: t('xwhmMonitoring.repairCenter.openUpgrade') }
      case 'site-silent': return { to: '/whm/accounts/health', label: t('xwhmMonitoring.repairCenter.openHealth') }
      case 'certificate': return { to: '/whm/ssl', label: t('xwhmMonitoring.repairCenter.openCertificates') }
      case 'updates-security': case 'updates-other': return null
    }
    return row.kind.startsWith('packages-') ? { to: '/whm/jobs', label: t('xwhmMonitoring.repairCenter.openJobs') } : null
  }

  /** The number at the end of a line. */
  const amount = (row: Row): string | null =>
    row.bytes !== undefined ? size(row.bytes)
      : row.count !== undefined && row.kind !== 'trash' ? formatNumber(row.count, locale) : null

  /** What a repair did. One that failed keeps the name of what was tried. */
  const past = (entry: Past): string => {
    if (entry.failed !== undefined) return title(entry)
    switch (entry.kind) {
      case 'service-start': return t('xwhmMonitoring.repairCenter.pastStarted', { name: own(entry.what) })
      case 'table-repair': return t('xwhmMonitoring.repairCenter.pastTable')
      case 'updates-security': case 'updates-other': return t('xwhmMonitoring.repairCenter.pastUpdates', { count: entry.count ?? 0 })
      case 'files-owner': case 'files-open': return t('xwhmMonitoring.repairCenter.pastFiles', { count: entry.count ?? 0 })
      case 'zone-silent': return t('xwhmMonitoring.repairCenter.pastZones', { count: entry.together })
      case 'record-gone': return t('xwhmMonitoring.repairCenter.pastRecord')
      case 'config-file': return t('xwhmMonitoring.repairCenter.pastSettings')
      case 'php-pool': return t('xwhmMonitoring.repairCenter.pastPhp')
      case 'certificate': return t('xwhmMonitoring.repairCenter.pastCertificates', { count: entry.together })
      case 'mail-waiting': return t('xwhmMonitoring.repairCenter.pastMail')
    }
    return entry.kind.startsWith('packages-') ? t('xwhmMonitoring.repairCenter.pastPackages')
      : t('xwhmMonitoring.repairCenter.pastFreed', { size: size(entry.bytes) })
  }

  /** What was freed or repaired, under a past entry. */
  const pastTarget = (entry: Past): { readonly text: string; readonly named: boolean } | null => {
    if (entry.together > 1 || entry.kind === 'service-start') return null
    if (['logs', 'package-cache', 'kernels', 'trash'].includes(entry.kind)) return entry.failed === undefined ? { text: title(entry), named: false } : null
    return entry.what ? { text: entry.what, named: true } : null
  }

  const reasons: Readonly<Record<string, string>> = {
    certificate_refused: t('xwhmMonitoring.repairCenter.whyCertificate'), files_left: t('xwhmMonitoring.repairCenter.whyFilesLeft'),
    gone: t('xwhmMonitoring.repairCenter.whyGone'), job_failed: t('xwhmMonitoring.repairCenter.whyJob'), keep_failed: t('xwhmMonitoring.repairCenter.whyNoCopy'),
    no_room: t('xwhmMonitoring.repairCenter.whyNoRoom'), others_need_it: t('xwhmMonitoring.repairCenter.whyNeeded'),
    service_stays_down: t('xwhmMonitoring.repairCenter.whyStaysDown'), table_not_repaired: t('xwhmMonitoring.repairCenter.whyTable'),
    table_unreadable: t('xwhmMonitoring.repairCenter.whyTable'), target_is_back: t('xwhmMonitoring.repairCenter.whyTargetBack'),
    zone_stays_silent: t('xwhmMonitoring.repairCenter.whyZone'),
  }
  const reason = (code: string): string => reasons[code] ?? t('xwhmMonitoring.repairCenter.whyOther')

  return { areas, summary, title, target, note, help, amount, past, pastTarget, reason, size }
}
