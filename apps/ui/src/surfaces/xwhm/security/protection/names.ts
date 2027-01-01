import { useMemo } from 'react'
import { useSecurityText } from '../i18n.ts'
import '../messages.ts'

/** What usually answers at a port; the names of programs and protocols are the same in every language. */
export const PORT_NAMES: Readonly<Record<string, string>> = {
  21: 'FTP', 22: 'SSH', 23: 'Telnet', 25: 'SMTP', 53: 'DNS', 80: 'HTTP', 110: 'POP3', 143: 'IMAP', 443: 'HTTPS',
  445: 'SMB', 465: 'SMTPS', 587: 'SMTP', 993: 'IMAPS', 995: 'POP3S', 1433: 'SQL Server', 2049: 'NFS', 2078: 'WebDAV',
  2080: 'CalDAV', 2083: 'xPanel', 2087: 'xWHM', 2096: 'xMail', 3306: 'MariaDB', 3389: 'RDP', 5060: 'SIP',
  5432: 'PostgreSQL', 5900: 'VNC', 6379: 'Redis', 8080: 'HTTP', 27017: 'MongoDB',
}

export const portName = (port: string) => PORT_NAMES[port] ? `${port} · ${PORT_NAMES[port]}` : port

/** Every country and region with a code of two letters. */
export function countryCodes(): readonly string[] {
  const names = new Intl.DisplayNames(['en'], { type: 'region', fallback: 'none' })
  const letters = [...'ABCDEFGHIJKLMNOPQRSTUVWXYZ']
  // Groups and withdrawn codes, which no address belongs to.
  const none = new Set(['EU', 'EZ', 'UN', 'QO', 'XA', 'XB', 'ZZ', 'AN', 'BU', 'CS', 'DD', 'FX', 'NT', 'SU', 'TP', 'YD', 'YU', 'ZR'])
  return letters.flatMap(a => letters.map(b => a + b)).filter(code => !none.has(code) && names.of(code))
}

/** The names of what the history counts, in the reader's language. */
export function useNames() {
  const { t, locale } = useSecurityText()
  return useMemo(() => {
    const regions = new Intl.DisplayNames([locale], { type: 'region' })
    const kinds: Readonly<Record<string, string>> = {
      listed: t('xwhmSecurity.protection.kindListed'),
      crawler: t('xwhmSecurity.protection.aiCrawler'),
      held: t('xwhmSecurity.protection.kindHeld'),
      direct: t('xwhmSecurity.protection.kindDirect'),
      speed: t('xwhmSecurity.protection.kindSpeed'),
      check: t('xwhmSecurity.protection.kindCheck'),
      scanner: t('xwhmSecurity.protection.kindScanner'),
      protocol: t('xwhmSecurity.protection.kindProtocol'),
      file: t('xwhmSecurity.protection.kindFile'),
      command: t('xwhmSecurity.protection.kindCommand'),
      php: t('xwhmSecurity.protection.kindPhp'),
      script: t('xwhmSecurity.protection.kindScript'),
      browser: t('xwhmSecurity.protection.kindBrowser'),
      database: t('xwhmSecurity.protection.kindDatabase'),
      session: t('xwhmSecurity.protection.kindSession'),
      leak: t('xwhmSecurity.protection.kindLeak'),
      other: t('xwhmSecurity.protection.kindOther'),
    }
    const gates: Readonly<Record<string, string>> = {
      blocked: t('xwhmSecurity.protection.gateBlocked'),
      known: t('xwhmSecurity.protection.gateKnown'),
      country: t('xwhmSecurity.protection.gateCountry'),
      flood: t('xwhmSecurity.protection.gateFlood'),
      closed: t('xwhmSecurity.protection.gateClosed'),
      listed: t('xwhmSecurity.protection.gateListed'),
      speed: t('xwhmSecurity.protection.gateSpeed'),
      check: t('xwhmSecurity.protection.gateCheck'),
      rules: t('xwhmSecurity.protection.gateRules'),
      watched: t('xwhmSecurity.protection.gateWatched'),
    }
    const doors: Readonly<Record<string, string>> = {
      web: t('xwhmSecurity.protection.doorWeb'),
      delivery: t('xwhmSecurity.protection.doorDelivery'),
      dns: 'DNS',
      ssh: 'SSH',
      admin: 'xWHM',
      panel: 'xPanel',
      webmail: 'xMail',
      mail: t('xwhmSecurity.protection.doorMail'),
      files: t('xwhmSecurity.protection.doorFiles'),
      ftp: 'FTP',
    }
    return {
      door: (id: string) => doors[id] ?? id,
      country: (code: string) => /^[A-Z]{2}$/.test(code) ? regions.of(code) ?? code : t('xwhmSecurity.protection.unknownCountry'),
      kind: (kind: string) => kinds[kind] ?? kind,
      gate: (gate: string) => gates[gate] ?? gate,
    }
  }, [t, locale])
}
