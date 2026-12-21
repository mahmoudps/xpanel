import { useI18n } from '../../../lib/i18n.tsx'
import type { LocaleCode } from '../../../lib/types.ts'

export interface DomainCopy {
  readonly common: {
    readonly domain: string
    readonly selectDomain: string
    readonly noDomains: string
    readonly docRoot: string
    readonly type: string
    readonly status: string
    readonly active: string
    readonly suspended: string
    readonly unlimited: string
    readonly yes: string
    readonly no: string
    readonly copy: string
    readonly copied: string
    readonly inspect: string
    readonly saved: string
    readonly saveFailed: string
    readonly reload: string
    readonly remove: string
    readonly update: string
    readonly actions: string
    readonly updatedAt: string
    readonly createdAt: string
    readonly created: string
    readonly deleted: string
    readonly none: string
    readonly path: string
    readonly target: string
    readonly optional: string
    readonly hostAgentUnavailable: string
  }
  readonly domains: {
    readonly addDomain: string
    readonly renamePrimary: string
    readonly renamePrimaryDesc: string
    readonly currentPrimary: string
    readonly newPrimary: string
    readonly keepOldAlias: string
    readonly renameAction: string
    readonly renameSuccess: string
    readonly searchPlaceholder: string
    readonly filterAll: string
    readonly kindPrimary: string
    readonly kindAddon: string
    readonly kindSubdomain: string
    readonly kindAlias: string
    readonly wildcardBadge: string
    readonly forceHttps: string
    readonly enableForceHttps: string
    readonly disableForceHttps: string
    readonly phpAndRuntime: string
    readonly sslColumn: string
    readonly sslBound: string
    readonly sslNone: string
    readonly siteSettingsAction: string
    readonly zoneEditorAction: string
    readonly inspectTlsAction: string
    readonly editRootAction: string
    readonly deleteTitle: string
    readonly deleteDesc: string
    readonly cannotRemoveDeps: string
    readonly cannotRemovePrimary: string
    readonly wizardTitle: string
    readonly wizardDesc: string
    readonly stepIdentity: string
    readonly stepRuntime: string
    readonly stepReview: string
    readonly domainNameLabel: string
    readonly domainNamePlaceholder: string
    readonly domainNameHint: string
    readonly parentDomainLabel: string
    readonly siteTypeLabel: string
    readonly siteTypePhp: string
    readonly siteTypeStatic: string
    readonly siteTypeProxy: string
    readonly docRootHint: string
    readonly aliasInheritedHint: string
    readonly autoDnsLabel: string
    readonly autoDnsDesc: string
    readonly preflightReady: string
    readonly preflightInvalidName: string
    readonly preflightDuplicate: string
    readonly preflightNeedParent: string
    readonly dryRunKind: string
    readonly dryRunDocRoot: string
    readonly dryRunDns: string
    readonly drawerEditTitle: string
    readonly saveDocRoot: string
    readonly tlsStatusTitle: string
    readonly tlsCovered: string
    readonly tlsUncovered: string
    readonly tlsIssuer: string
    readonly tlsExpires: string
    readonly quotaPrimary: string
    readonly quotaAddons: string
    readonly quotaSubdomains: string
    readonly quotaAliases: string
    readonly bulkHttpsDone: string
  }
  readonly siteSettings: {
    readonly tabGeneral: string
    readonly tabPhp: string
    readonly tabDirectives: string
    readonly tabTraffic: string
    readonly docRootLabel: string
    readonly runDirLabel: string
    readonly runDirHint: string
    readonly pathQuotaLabel: string
    readonly unlimitedQuotaLabel: string
    readonly quotaReady: string
    readonly quotaUsed: string
    readonly quotaNotApplied: string
    readonly quotaUnavailable: string
    readonly quotaUnsupported: Readonly<Record<'filesystem' | 'mount_option' | 'tool', string>>
    readonly expiresAtLabel: string
    readonly expiresAtHint: string
    readonly visitorLogLabel: string
    readonly visitorLogDesc: string
    readonly stoppedMessageLabel: string
    readonly sitePowerTitle: string
    readonly stopSite: string
    readonly startSite: string
    readonly stoppedByAdminNote: string
    readonly phpVersionLabel: string
    readonly phpHandlerLabel: string
    readonly fpmModeLabel: string
    readonly fpmMaxChildrenLabel: string
    readonly fpmMaxRequestsLabel: string
    readonly fpmIdleTimeoutLabel: string
    readonly openBasedirLabel: string
    readonly openBasedirDesc: string
    readonly savePhp: string
    readonly saveGeneral: string
    readonly nginxIncludeLabel: string
    readonly apacheIncludeLabel: string
    readonly userIniLabel: string
    readonly userIniHint: string
    readonly customHeadersLabel: string
    readonly customHeadersHint: string
    readonly cacheBypassLabel: string
    readonly cacheBypassHint: string
    readonly directivesSecurityNote: string
    readonly saveDirectives: string
    readonly resetDirectives: string
    readonly resetDirectivesDesc: string
    readonly trafficLimitTitle: string
    readonly siteConnectionsLabel: string
    readonly ipConnectionsLabel: string
    readonly rateKbLabel: string
    readonly denyRulesTitle: string
    readonly denyRuleName: string
    readonly denyRuleDir: string
    readonly denyRuleExt: string
    readonly addDenyRule: string
    readonly saveTraffic: string
    readonly aliasReadOnlyNotice: string
  }
  readonly staging: {
    readonly createCopy: string
    readonly searchPlaceholder: string
    readonly stateReady: string
    readonly stateIncomplete: string
    readonly stateUnknown: string
    readonly stateNone: string
    readonly filesCount: string
    readonly promotedAt: string
    readonly reviewAndPromote: string
    readonly discard: string
    readonly discardTitle: string
    readonly discardDesc: string
    readonly reviewTitle: string
    readonly reviewDesc: string
    readonly liveFolder: string
    readonly stagingFolder: string
    readonly diffFile: string
    readonly diffChange: string
    readonly diffSize: string
    readonly changeAdd: string
    readonly changeUpdate: string
    readonly changeRemove: string
    readonly promoteNote: string
    readonly promoteAction: string
    readonly noDiffChanges: string
    readonly copyStarted: string
    readonly promotedSuccess: string
    readonly discardedSuccess: string
    readonly copyUnfinished: string
    readonly promoteUnfinished: (applied: string, total: string) => string
    readonly discardUnfinished: string
  }
  readonly redirects: {
    readonly tabPathRules: string
    readonly tabDomainRedirects: string
    readonly addRedirect: string
    readonly editRedirect: string
    readonly statusCode: string
    readonly permanent301: string
    readonly temporary302: string
    readonly fromPath: string
    readonly fromPathHint: string
    readonly toUrl: string
    readonly toUrlHint: string
    readonly searchPlaceholder: string
    readonly deleteTitle: string
    readonly deleteDesc: string
    readonly unmanagedLinesLabel: string
    readonly engineBlocked: string
    readonly domainTargetLabel: string
    readonly keepPathLabel: string
    readonly keepPathHint: string
    readonly keepPathUrlInvalid: string
    readonly keepsPath: string
    readonly dropsPath: string
    readonly clearRedirect: string
    readonly saveDomainRedirect: string
    readonly inheritedAlias: string
    readonly rulePathInvalid: string
    readonly ruleUrlInvalid: string
  }
  readonly reverseProxy: {
    readonly tabDomainMode: string
    readonly tabPathRules: string
    readonly tabProjects: string
    readonly servingMode: string
    readonly modePhp: string
    readonly modeStatic: string
    readonly modeProxy: string
    readonly upstreamUrl: string
    readonly upstreamHint: string
    readonly websocketLabel: string
    readonly websocketDesc: string
    readonly hostHeaderLabel: string
    readonly hostClient: string
    readonly hostUpstream: string
    readonly customHeadersLabel: string
    readonly addHeader: string
    readonly headerName: string
    readonly headerValue: string
    readonly configureProxy: string
    readonly addPathRule: string
    readonly pathPrefix: string
    readonly addProject: string
    readonly editProject: string
    readonly projectName: string
    readonly projectDomains: string
    readonly projectDomainsHint: string
    readonly projectNote: string
    readonly proxyCache: string
    readonly proxyGzip: string
    readonly projectSsl: string
    readonly rulesCount: string
    readonly manageRules: string
    readonly deleteProjectTitle: string
    readonly deleteProjectDesc: string
    readonly deleteRuleTitle: string
    readonly deleteRuleDesc: string
    readonly hasAliasesBlocked: string
    readonly hasRedirectBlocked: string
  }
  readonly zoneEditor: {
    readonly zoneLabel: string
    readonly addRecord: string
    readonly editRecord: string
    readonly createZone: string
    readonly deleteZone: string
    readonly deleteZoneTitle: string
    readonly deleteZoneDesc: string
    readonly deleteRecordTitle: string
    readonly deleteRecordDesc: string
    readonly recordName: string
    readonly recordNameHint: string
    readonly recordType: string
    readonly ttlSeconds: string
    readonly priority: string
    readonly recordValue: string
    readonly serialLabel: string
    readonly filterAll: string
    readonly searchPlaceholder: string
    readonly invalidName: string
    readonly invalidTtl: string
    readonly invalidPriority: string
    readonly invalidIpv4: string
    readonly invalidIpv6: string
    readonly invalidHost: string
    readonly invalidValue: string
    readonly emptyZoneDesc: string
    readonly uncreatedZoneTitle: string
    readonly uncreatedZoneDesc: string
  }
  readonly dynamicDns: {
    readonly createHostname: string
    readonly searchPlaceholder: string
    readonly hostname: string
    readonly zone: string
    readonly recordType: string
    readonly description: string
    readonly lastChanged: string
    readonly pendingPublish: string
    readonly activeState: string
    readonly updateUrl: string
    readonly rotateSecret: string
    readonly rotateTitle: string
    readonly rotateDesc: string
    readonly deleteTitle: string
    readonly deleteDesc: string
    readonly issuedTitle: string
    readonly issuedWarning: string
    readonly credentialId: string
    readonly credentialSecret: string
    readonly updateUrlLabel: string
    readonly curlExampleLabel: string
    readonly endpointNote: string
    readonly invalidHostname: string
  }
  readonly cloudflare: {
    readonly linked: string
    readonly notLinked: string
    readonly zoneId: string
    readonly purgeCache: string
    readonly purgeSuccess: string
    readonly inspectZone: string
    readonly zoneDetailsTitle: string
    readonly zoneStatus: string
    readonly sslMode: string
    readonly nameservers: string
    readonly observedAt: string
    readonly paused: string
    readonly truncatedNotice: string
    readonly recordName: string
    readonly localRecords: string
    readonly cloudflareRecords: string
    readonly proxied: string
    readonly stateMatch: string
    readonly stateDiffers: string
    readonly stateMissingRemote: string
    readonly stateOnlyRemote: string
    readonly notLinkedHint: string
    readonly searchPlaceholder: string
  }
  readonly sitePublisher: {
    readonly stepSite: string
    readonly stepTemplate: string
    readonly stepPreview: string
    readonly docRootPath: string
    readonly recoveryStatus: string
    readonly backupCreated: string
    readonly indexFilesTitle: string
    readonly fileName: string
    readonly fileState: string
    readonly fileSize: string
    readonly filePresent: string
    readonly fileMissing: string
    readonly restoreBackup: string
    readonly restoreTitle: string
    readonly restoreDesc: string
    readonly templateLabel: string
    readonly tplComingSoon: string
    readonly tplComingSoonDesc: string
    readonly tplMaintenance: string
    readonly tplMaintenanceDesc: string
    readonly tplBusinessCard: string
    readonly tplBusinessCardDesc: string
    readonly pageLanguage: string
    readonly langEn: string
    readonly langAr: string
    readonly pageTitle: string
    readonly pageMessage: string
    readonly contactEmail: string
    readonly contactPhone: string
    readonly generatePreview: string
    readonly previewTitle: string
    readonly previewEmpty: string
    readonly publishNow: string
    readonly publishedToast: string
    readonly rolledBackToast: string
    readonly recoveryNone: string
    readonly recoveryPrepared: string
    readonly recoveryPublished: string
    readonly recoveryRestored: string
    readonly dryRunArchive: string
    readonly dryRunWriteIndex: string
    readonly noEligibleDomains: string
  }
}

const EN_COPY: DomainCopy = {
  common: {
    domain: 'Domain',
    selectDomain: 'Select domain',
    noDomains: 'No domains available for this account.',
    docRoot: 'Document root',
    type: 'Type',
    status: 'Status',
    active: 'Active',
    suspended: 'Suspended',
    unlimited: 'Unlimited',
    yes: 'Yes',
    no: 'No',
    copy: 'Copy',
    copied: 'Copied to clipboard',
    inspect: 'Inspect',
    saved: 'Changes saved',
    saveFailed: 'Could not save changes',
    reload: 'Reload',
    remove: 'Remove',
    update: 'Update',
    actions: 'Actions',
    updatedAt: 'Updated',
    createdAt: 'Created',
    created: 'Created successfully',
    deleted: 'Removed successfully',
    none: 'None',
    path: 'Path',
    target: 'Target',
    optional: 'Optional',
    hostAgentUnavailable: 'The host service is currently disconnected.',
  },
  domains: {
    addDomain: 'Add domain',
    renamePrimary: 'Rename primary domain',
    renamePrimaryDesc: 'Rename your account primary domain and update matching subdomains.',
    currentPrimary: 'Current primary domain',
    newPrimary: 'New primary domain',
    keepOldAlias: 'Keep previous domain as an alias',
    renameAction: 'Rename domain',
    renameSuccess: 'Primary domain renamed',
    searchPlaceholder: 'Search domains or document roots...',
    filterAll: 'All',
    kindPrimary: 'Primary',
    kindAddon: 'Addon',
    kindSubdomain: 'Subdomain',
    kindAlias: 'Alias',
    wildcardBadge: 'Wildcard',
    forceHttps: 'Force HTTPS',
    enableForceHttps: 'Enable Force HTTPS',
    disableForceHttps: 'Disable Force HTTPS',
    phpAndRuntime: 'PHP & Runtime',
    sslColumn: 'Certificate',
    sslBound: 'Certificate attached',
    sslNone: 'No certificate',
    siteSettingsAction: 'Site settings',
    zoneEditorAction: 'Zone editor',
    inspectTlsAction: 'Inspect TLS coverage',
    editRootAction: 'Edit document root',
    deleteTitle: 'Delete domain',
    deleteDesc: 'The site stops working and its settings are removed from your account. The files stay on disk. This cannot be undone.',
    cannotRemoveDeps: 'Remove dependent subdomains, aliases, or service users first.',
    cannotRemovePrimary: 'Primary domains cannot be deleted.',
    wizardTitle: 'Add domain',
    wizardDesc: 'Configure a new addon domain, subdomain, or alias.',
    stepIdentity: 'Identity',
    stepRuntime: 'Runtime & Path',
    stepReview: 'Review',
    domainNameLabel: 'Domain name',
    domainNamePlaceholder: 'example.com or app.example.com',
    domainNameHint: 'Enter the full canonical domain name without http:// or www.',
    parentDomainLabel: 'Parent domain',
    siteTypeLabel: 'Site runtime',
    siteTypePhp: 'PHP',
    siteTypeStatic: 'Static files',
    siteTypeProxy: 'Reverse proxy',
    docRootHint: 'Relative directory or path inside your home folder. Leave blank for the default path.',
    aliasInheritedHint: 'Aliases inherit document root and runtime from their parent domain.',
    autoDnsLabel: 'Publish DNS record automatically',
    autoDnsDesc: 'Create an A record on linked DNS provider zones when available.',
    preflightReady: 'Domain configuration ready',
    preflightInvalidName: 'Enter a valid canonical domain name',
    preflightDuplicate: 'Domain already exists on this account',
    preflightNeedParent: 'Select a parent domain',
    dryRunKind: 'Domain type',
    dryRunDocRoot: 'Document root',
    dryRunDns: 'DNS automation',
    drawerEditTitle: 'Domain configuration',
    saveDocRoot: 'Save document root',
    tlsStatusTitle: 'TLS coverage',
    tlsCovered: 'Covered by valid certificate',
    tlsUncovered: 'No active certificate covers this name',
    tlsIssuer: 'Issuer',
    tlsExpires: 'Expires',
    quotaPrimary: 'Primary domain',
    quotaAddons: 'Addon domains',
    quotaSubdomains: 'Subdomains',
    quotaAliases: 'Aliases',
    bulkHttpsDone: 'Force HTTPS updated for selected domains',
  },
  siteSettings: {
    tabGeneral: 'Paths & Lifecycle',
    tabPhp: 'PHP & Isolation',
    tabDirectives: 'Server Directives',
    tabTraffic: 'Traffic & Access Rules',
    docRootLabel: 'Document root',
    runDirLabel: 'Run directory',
    runDirHint: 'Optional subfolder inside the document root (for example public).',
    pathQuotaLabel: 'Site disk limit (MB)',
    unlimitedQuotaLabel: 'No disk limit for this site',
    quotaReady: 'Counts the files in the document root.',
    quotaUsed: 'Used now:',
    quotaNotApplied: 'The server has not applied the saved limit.',
    quotaUnavailable: 'The server did not report its disk limits.',
    quotaUnsupported: {
      filesystem: 'Not available: a site disk limit needs the XFS filesystem.',
      mount_option: 'Not available: the XFS filesystem is mounted without the prjquota option.',
      tool: 'Not available: the xfsprogs package is not installed.',
    },
    expiresAtLabel: 'Site expiry date',
    expiresAtHint: 'Optional YYYY-MM-DD date to suspend the site automatically.',
    visitorLogLabel: 'Record visitor access details',
    visitorLogDesc: 'Include visitor IP address, URL, and referrer in raw access logs.',
    stoppedMessageLabel: 'Stopped site page message',
    sitePowerTitle: 'Site availability',
    stopSite: 'Stop site',
    startSite: 'Start site',
    stoppedByAdminNote: 'Stopped by server administrator; contact support to re-enable.',
    phpVersionLabel: 'PHP version',
    phpHandlerLabel: 'PHP handler',
    fpmModeLabel: 'PHP-FPM pool mode',
    fpmMaxChildrenLabel: 'Max children',
    fpmMaxRequestsLabel: 'Max requests per worker',
    fpmIdleTimeoutLabel: 'Idle timeout (seconds)',
    openBasedirLabel: 'PHP open_basedir isolation',
    openBasedirDesc: 'Restrict PHP file access to this document root and the account temp directory.',
    savePhp: 'Apply PHP settings',
    saveGeneral: 'Save path & lifecycle settings',
    nginxIncludeLabel: 'Custom Nginx directives',
    apacheIncludeLabel: 'Custom Apache directives',
    userIniLabel: 'PHP .user.ini overrides',
    userIniHint: 'One key = value pair per line.',
    customHeadersLabel: 'Custom response headers',
    customHeadersHint: 'One Header-Name: value per line.',
    cacheBypassLabel: 'Cache bypass paths',
    cacheBypassHint: 'One path prefix per line (e.g. /checkout).',
    directivesSecurityNote: 'Privileged directives (user, pid, root, alias, LoadModule, SuexecUserGroup) are blocked and automatically validated before reload.',
    saveDirectives: 'Test & apply directives',
    resetDirectives: 'Clear custom directives',
    resetDirectivesDesc: 'Your custom directives are deleted and the site uses the standard configuration. This cannot be undone.',
    trafficLimitTitle: 'Connection & bandwidth limits',
    siteConnectionsLabel: 'Max concurrent site connections',
    ipConnectionsLabel: 'Max connections per IP',
    rateKbLabel: 'Bandwidth limit per connection (KB/s)',
    denyRulesTitle: 'Extension deny rules',
    denyRuleName: 'Rule name',
    denyRuleDir: 'Directory',
    denyRuleExt: 'Extensions (comma-separated)',
    addDenyRule: 'Add rule',
    saveTraffic: 'Save traffic & deny rules',
    aliasReadOnlyNotice: 'This domain is an alias and inherits runtime and path settings from its parent domain.',
  },
  staging: {
    createCopy: 'Create staging copy',
    searchPlaceholder: 'Search domains...',
    stateReady: 'Ready',
    stateIncomplete: 'Incomplete',
    stateUnknown: 'Needs review',
    stateNone: 'Not staged',
    filesCount: 'Staged files',
    promotedAt: 'Last promoted',
    reviewAndPromote: 'Review & promote',
    discard: 'Discard staging',
    discardTitle: 'Discard staging copy',
    discardDesc: 'The staging folder of this domain moves to the account trash, where you can restore it.',
    reviewTitle: 'Review staging changes',
    reviewDesc: 'Compare modified files between staging and live before promoting.',
    liveFolder: 'Live directory',
    stagingFolder: 'Staging directory',
    diffFile: 'File path',
    diffChange: 'Change',
    diffSize: 'Size',
    changeAdd: 'Added',
    changeUpdate: 'Modified',
    changeRemove: 'Removed',
    promoteNote: 'The live site changes at once. Replaced live files go to the trash, where you can restore them.',
    promoteAction: 'Promote to live',
    noDiffChanges: 'No file differences detected between staging and live.',
    copyStarted: 'Staging copy created',
    promotedSuccess: 'Staging changes promoted to live',
    discardedSuccess: 'Staging copy moved to trash',
    copyUnfinished: 'The copy did not finish; check it before you use it',
    promoteUnfinished: (applied, total) => `The promotion did not finish: ${applied} of ${total} files reached the live site. Check the live site, then compare again.`,
    discardUnfinished: 'The staging copy may not be fully removed; check its folder',
  },
  redirects: {
    tabPathRules: 'Path Redirects',
    tabDomainRedirects: 'Domain Redirects',
    addRedirect: 'Add redirect',
    editRedirect: 'Edit redirect',
    statusCode: 'Redirect type',
    permanent301: '301 Permanent',
    temporary302: '302 Temporary',
    fromPath: 'From path',
    fromPathHint: 'Path prefix on this domain (e.g. / or /old-section). Matches nested paths automatically.',
    toUrl: 'Destination URL',
    toUrlHint: 'Full http:// or https:// destination URL.',
    searchPlaceholder: 'Search redirect paths or URLs...',
    deleteTitle: 'Remove redirect rule',
    deleteDesc: 'Visitors are no longer redirected from this path. This cannot be undone, but you can add the rule again.',
    unmanagedLinesLabel: 'Preserved custom lines',
    engineBlocked: 'Path redirects require the Apache web engine.',
    domainTargetLabel: 'Whole-domain destination URL',
    keepPathLabel: 'Keep the path',
    keepPathHint: 'A visitor to /shop/item?id=7 goes to the same path and query at the destination. Off: every visitor goes to the destination URL itself.',
    keepPathUrlInvalid: 'To keep the path, use a destination URL without ?, #, % or $.',
    keepsPath: 'Keeps the path',
    dropsPath: 'Sends every page to this URL',
    clearRedirect: 'Clear redirect',
    saveDomainRedirect: 'Save domain redirect',
    inheritedAlias: 'Aliases inherit redirects from their parent domain.',
    rulePathInvalid: 'Path must start with / and contain no spaces or dot segments.',
    ruleUrlInvalid: 'Enter a valid http:// or https:// URL.',
  },
  reverseProxy: {
    tabDomainMode: 'Domain Serving Mode',
    tabPathRules: 'Path Proxy Rules',
    tabProjects: 'Proxy Projects',
    servingMode: 'Serving mode',
    modePhp: 'PHP document root',
    modeStatic: 'Static document root',
    modeProxy: 'Reverse proxy',
    upstreamUrl: 'Upstream URL',
    upstreamHint: 'Example: http://127.0.0.1:3000 or an administrator-allowed host.',
    websocketLabel: 'Relay WebSocket upgrades',
    websocketDesc: 'Forward Upgrade and Connection headers for real-time applications.',
    hostHeaderLabel: 'Host header',
    hostClient: 'Preserve visitor Host header',
    hostUpstream: 'Use upstream host',
    customHeadersLabel: 'Upstream request headers',
    addHeader: 'Add header',
    headerName: 'Header name',
    headerValue: 'Header value',
    configureProxy: 'Configure proxy',
    addPathRule: 'Add path rule',
    pathPrefix: 'Path prefix',
    addProject: 'Create proxy project',
    editProject: 'Edit proxy project',
    projectName: 'Project name',
    projectDomains: 'Domains',
    projectDomainsHint: 'Comma-separated canonical domain names.',
    projectNote: 'Note',
    proxyCache: 'Enable proxy cache',
    proxyGzip: 'Enable gzip compression',
    projectSsl: 'Enable HTTPS listener',
    rulesCount: 'Rules',
    manageRules: 'Manage rules',
    deleteProjectTitle: 'Delete proxy project',
    deleteProjectDesc: 'The addresses of this project stop reaching its service, and its routing is deleted. This cannot be undone.',
    deleteRuleTitle: 'Delete proxy rule',
    deleteRuleDesc: 'This address stops reaching its service. This cannot be undone, but you can add the rule again.',
    hasAliasesBlocked: 'Domains with aliases cannot switch serving mode directly.',
    hasRedirectBlocked: 'Clear the active domain redirect before enabling reverse proxy.',
  },
  zoneEditor: {
    zoneLabel: 'DNS zone',
    addRecord: 'Add record',
    editRecord: 'Edit record',
    createZone: 'Initialize zone',
    deleteZone: 'Delete zone',
    deleteZoneTitle: 'Delete DNS zone',
    deleteZoneDesc: 'All DNS records of this zone are deleted, and its site and mail stop being found. This cannot be undone.',
    deleteRecordTitle: 'Delete DNS record',
    deleteRecordDesc: 'The record is removed from the zone at once. You can undo this right after.',
    recordName: 'Record name',
    recordNameHint: 'Use @ for zone apex, * for wildcard, or a relative host label (e.g. www, _dmarc).',
    recordType: 'Record type',
    ttlSeconds: 'TTL (seconds)',
    priority: 'Priority',
    recordValue: 'Record value',
    serialLabel: 'SOA serial',
    filterAll: 'All types',
    searchPlaceholder: 'Search record names or values...',
    invalidName: 'Use lowercase labels, @, or * without spaces.',
    invalidTtl: 'TTL must be an integer between 0 and 2147483647.',
    invalidPriority: 'Priority must be an integer between 0 and 65535 for MX and SRV records.',
    invalidIpv4: 'Enter a valid IPv4 address.',
    invalidIpv6: 'Enter a valid IPv6 address.',
    invalidHost: 'Enter a valid hostname.',
    invalidValue: 'Record value cannot be empty.',
    emptyZoneDesc: 'Add your first DNS record to this zone.',
    uncreatedZoneTitle: 'No DNS zone saved yet',
    uncreatedZoneDesc: 'Add a record or initialize the zone to manage DNS records for this domain.',
  },
  dynamicDns: {
    createHostname: 'Create hostname',
    searchPlaceholder: 'Search dynamic hostnames...',
    hostname: 'Hostname',
    zone: 'DNS zone',
    recordType: 'Record type',
    description: 'Description',
    lastChanged: 'Last update',
    pendingPublish: 'Pending publish',
    activeState: 'Ready',
    updateUrl: 'Update URL',
    rotateSecret: 'Rotate token',
    rotateTitle: 'Rotate dynamic DNS token',
    rotateDesc: 'Generate a new secret immediately. Existing router or ddclient configurations using the old secret stop working. The old secret cannot be brought back.',
    deleteTitle: 'Delete dynamic DNS hostname',
    deleteDesc: 'The router can no longer update this hostname. The DNS record stays as it is. This cannot be undone.',
    issuedTitle: 'Dynamic DNS credential ready',
    issuedWarning: 'Store this secret now. It is displayed once and cannot be retrieved again.',
    credentialId: 'Update username / ID',
    credentialSecret: 'One-time secret',
    updateUrlLabel: 'dyndns2 update endpoint',
    curlExampleLabel: 'Client command preview',
    endpointNote: 'Authenticate with HTTP Basic auth using the credential ID and secret over HTTPS.',
    invalidHostname: 'Enter a lowercase hostname inside the selected DNS zone.',
  },
  cloudflare: {
    linked: 'Connected',
    notLinked: 'Not linked',
    zoneId: 'Zone ID',
    purgeCache: 'Purge cache',
    purgeSuccess: 'Cloudflare cache purge accepted',
    inspectZone: 'Inspect zone',
    zoneDetailsTitle: 'Zone comparison',
    zoneStatus: 'Zone status',
    sslMode: 'SSL/TLS mode',
    nameservers: 'Cloudflare nameservers',
    observedAt: 'Observed',
    paused: 'Paused',
    truncatedNotice: 'Showing the first 500 Cloudflare records.',
    recordName: 'Record name',
    localRecords: 'Local zone',
    cloudflareRecords: 'Cloudflare',
    proxied: 'Proxied',
    stateMatch: 'Matches',
    stateDiffers: 'Differs',
    stateMissingRemote: 'Missing on Cloudflare',
    stateOnlyRemote: 'Cloudflare only',
    notLinkedHint: 'Zone linking is managed by the server administrator.',
    searchPlaceholder: 'Search domains or zone IDs...',
  },
  sitePublisher: {
    stepSite: 'Select Site',
    stepTemplate: 'Template & Content',
    stepPreview: 'Preview & Publish',
    docRootPath: 'Served path',
    recoveryStatus: 'Recovery state',
    backupCreated: 'Backup created',
    indexFilesTitle: 'Current index files',
    fileName: 'File',
    fileState: 'State',
    fileSize: 'Size',
    filePresent: 'Present',
    fileMissing: 'Absent',
    restoreBackup: 'Restore backup',
    restoreTitle: 'Restore previous index files',
    restoreDesc: 'The published page moves to the trash and the index files it replaced return.',
    templateLabel: 'Template',
    tplComingSoon: 'Coming Soon',
    tplComingSoonDesc: 'Clean launch announcement page with contact details.',
    tplMaintenance: 'Under Maintenance',
    tplMaintenanceDesc: 'Temporary maintenance notice for visitors.',
    tplBusinessCard: 'Business Card',
    tplBusinessCardDesc: 'Minimal single-page contact and overview card.',
    pageLanguage: 'Page language',
    langEn: 'English (LTR)',
    langAr: 'Arabic (RTL)',
    pageTitle: 'Heading',
    pageMessage: 'Message',
    contactEmail: 'Contact email',
    contactPhone: 'Contact phone',
    generatePreview: 'Generate preview',
    previewTitle: 'Generated page preview',
    previewEmpty: 'Generate a preview to inspect the static page before publishing.',
    publishNow: 'Publish static page',
    publishedToast: 'Static page published',
    rolledBackToast: 'Previous index files restored',
    recoveryNone: 'No backup yet',
    recoveryPrepared: 'Backup prepared',
    recoveryPublished: 'Published',
    recoveryRestored: 'Restored',
    dryRunArchive: 'Archive full document root for 30 days before modifying files',
    dryRunWriteIndex: 'Write static index.html and remove conflicting default index files',
    noEligibleDomains: 'No active file-backed domains are eligible for Site Publisher.',
  },
}

const AR_COPY: DomainCopy = {
  common: {
    domain: 'النطاق',
    selectDomain: 'اختر النطاق',
    noDomains: 'لا توجد نطاقات متاحة لهذا الحساب.',
    docRoot: 'مجلد الجذر',
    type: 'النوع',
    status: 'الحالة',
    active: 'نشط',
    suspended: 'موقوف',
    unlimited: 'غير محدود',
    yes: 'نعم',
    no: 'لا',
    copy: 'نسخ',
    copied: 'تم النسخ إلى الحافظة',
    inspect: 'فحص',
    saved: 'تم حفظ التغييرات',
    saveFailed: 'تعذّر حفظ التغييرات',
    reload: 'إعادة التحميل',
    remove: 'إزالة',
    update: 'تحديث',
    actions: 'الإجراءات',
    updatedAt: 'آخر تحديث',
    createdAt: 'تاريخ الإنشاء',
    created: 'تم الإنشاء بنجاح',
    deleted: 'تم الحذف بنجاح',
    none: 'لا يوجد',
    path: 'المسار',
    target: 'الوجهة',
    optional: 'اختياري',
    hostAgentUnavailable: 'خدمة المضيف غير متصلة حاليًا.',
  },
  domains: {
    addDomain: 'إضافة نطاق',
    renamePrimary: 'تغيير النطاق الرئيسي',
    renamePrimaryDesc: 'تغيير النطاق الرئيسي للحساب وتحديث النطاقات الفرعية المرتبطة به.',
    currentPrimary: 'النطاق الرئيسي الحالي',
    newPrimary: 'النطاق الرئيسي الجديد',
    keepOldAlias: 'الاحتفاظ بالنطاق السابق كاسم مستعار',
    renameAction: 'تغيير النطاق',
    renameSuccess: 'تم تغيير النطاق الرئيسي',
    searchPlaceholder: 'ابحث في النطاقات أو مجلدات الجذر...',
    filterAll: 'الكل',
    kindPrimary: 'رئيسي',
    kindAddon: 'إضافي',
    kindSubdomain: 'فرعي',
    kindAlias: 'مستعار',
    wildcardBadge: 'شامل',
    forceHttps: 'إجبار HTTPS',
    enableForceHttps: 'تفعيل إجبار HTTPS',
    disableForceHttps: 'إيقاف إجبار HTTPS',
    phpAndRuntime: 'PHP وبيئة التشغيل',
    sslColumn: 'الشهادة',
    sslBound: 'شهادة مرفقة',
    sslNone: 'بدون شهادة',
    siteSettingsAction: 'إعدادات الموقع',
    zoneEditorAction: 'محرر منطقة DNS',
    inspectTlsAction: 'فحص تغطية TLS',
    editRootAction: 'تعديل مجلد الجذر',
    deleteTitle: 'حذف النطاق',
    deleteDesc: 'يتوقف الموقع وتُزال إعداداته من حسابك، وتبقى الملفات على القرص. لا يمكن التراجع.',
    cannotRemoveDeps: 'أزل النطاقات الفرعية أو الأسماء المستعارة أو مستخدمي الخدمة التابعين أولًا.',
    cannotRemovePrimary: 'لا يمكن حذف النطاق الرئيسي.',
    wizardTitle: 'إضافة نطاق',
    wizardDesc: 'إعداد نطاق إضافي أو نطاق فرعي أو اسم مستعار جديد.',
    stepIdentity: 'الهوية',
    stepRuntime: 'التشغيل والمسار',
    stepReview: 'المراجعة',
    domainNameLabel: 'اسم النطاق',
    domainNamePlaceholder: 'example.com أو app.example.com',
    domainNameHint: 'أدخل اسم النطاق الكامل بدون http:// أو www.',
    parentDomainLabel: 'النطاق الأصل',
    siteTypeLabel: 'نوع التشغيل',
    siteTypePhp: 'PHP',
    siteTypeStatic: 'ملفات ثابتة',
    siteTypeProxy: 'وكيل عكسي',
    docRootHint: 'مجلد نسبي أو مسار داخل مجلد الحساب. اتركه فارغًا للمسار الافتراضي.',
    aliasInheritedHint: 'يرث الاسم المستعار مجلد الجذر وبيئة التشغيل من النطاق الأصل.',
    autoDnsLabel: 'إنشاء سجل DNS تلقائيًا',
    autoDnsDesc: 'إنشاء سجل A لدى مزود DNS المرتبط عند توفره.',
    preflightReady: 'إعداد النطاق جاهز',
    preflightInvalidName: 'أدخل اسم نطاق صحيحًا',
    preflightDuplicate: 'النطاق موجود بالفعل في هذا الحساب',
    preflightNeedParent: 'اختر النطاق الأصل',
    dryRunKind: 'نوع النطاق',
    dryRunDocRoot: 'مجلد الجذر',
    dryRunDns: 'أتمتة DNS',
    drawerEditTitle: 'إعدادات النطاق',
    saveDocRoot: 'حفظ مجلد الجذر',
    tlsStatusTitle: 'تغطية TLS',
    tlsCovered: 'مغطى بشهادة صالحة',
    tlsUncovered: 'لا توجد شهادة نشطة تغطي هذا الاسم',
    tlsIssuer: 'الجهة المصدرة',
    tlsExpires: 'ينتهي في',
    quotaPrimary: 'النطاق الرئيسي',
    quotaAddons: 'النطاقات الإضافية',
    quotaSubdomains: 'النطاقات الفرعية',
    quotaAliases: 'الأسماء المستعارة',
    bulkHttpsDone: 'تم تحديث إجبار HTTPS للنطاقات المحددة',
  },
  siteSettings: {
    tabGeneral: 'المسارات ودورة الحياة',
    tabPhp: 'PHP والعزل',
    tabDirectives: 'توجيهات الخادم',
    tabTraffic: 'المرور وقواعد المنع',
    docRootLabel: 'مجلد الجذر',
    runDirLabel: 'مجلد التشغيل',
    runDirHint: 'مجلد فرعي اختياري داخل مجلد الجذر (مثل public).',
    pathQuotaLabel: 'حد مساحة الموقع (ميغابايت)',
    unlimitedQuotaLabel: 'بلا حد لمساحة هذا الموقع',
    quotaReady: 'يشمل الملفات الموجودة في جذر المستندات.',
    quotaUsed: 'المستخدم الآن:',
    quotaNotApplied: 'لم يطبّق الخادم الحد المحفوظ.',
    quotaUnavailable: 'لم يُبلغ الخادم عن حدود المساحة لديه.',
    quotaUnsupported: {
      filesystem: 'غير متاح: يتطلب حد مساحة الموقع نظام الملفات XFS.',
      mount_option: 'غير متاح: نظام الملفات XFS مركّب دون الخيار prjquota.',
      tool: 'غير متاح: الحزمة xfsprogs غير مثبّتة.',
    },
    expiresAtLabel: 'تاريخ انتهاء الموقع',
    expiresAtHint: 'تاريخ اختياري بصيغة YYYY-MM-DD لإيقاف الموقع تلقائيًا.',
    visitorLogLabel: 'تسجيل تفاصيل الزوار',
    visitorLogDesc: 'تضمين عنوان IP والرابط والمُحيل في سجلات الوصول.',
    stoppedMessageLabel: 'رسالة صفحة إيقاف الموقع',
    sitePowerTitle: 'حالة تشغيل الموقع',
    stopSite: 'إيقاف الموقع',
    startSite: 'تشغيل الموقع',
    stoppedByAdminNote: 'تم إيقافه من قبل مدير الخادم؛ تواصل مع الدعم لإعادة التفعيل.',
    phpVersionLabel: 'إصدار PHP',
    phpHandlerLabel: 'معالج PHP',
    fpmModeLabel: 'وضع تجمع PHP-FPM',
    fpmMaxChildrenLabel: 'الحد الأقصى للعمليات',
    fpmMaxRequestsLabel: 'أقصى طلبات لكل عملية',
    fpmIdleTimeoutLabel: 'مهلة الخمول (بالثواني)',
    openBasedirLabel: 'عزل PHP open_basedir',
    openBasedirDesc: 'قصر وصول PHP على مجلد الجذر ومجلد الملفات المؤقتة للحساب.',
    savePhp: 'تطبيق إعدادات PHP',
    saveGeneral: 'حفظ المسار ودورة الحياة',
    nginxIncludeLabel: 'توجيهات Nginx المخصصة',
    apacheIncludeLabel: 'توجيهات Apache المخصصة',
    userIniLabel: 'تجاوزات ‎.user.ini لـ PHP',
    userIniHint: 'مفتاح = قيمة في كل سطر.',
    customHeadersLabel: 'ترويسات الاستجابة المخصصة',
    customHeadersHint: 'اسم الترويسة: القيمة في كل سطر.',
    cacheBypassLabel: 'مسارات تجاوز التخزين المؤقت',
    cacheBypassHint: 'بادئة مسار واحدة في كل سطر (مثل /checkout).',
    directivesSecurityNote: 'التوجيهات الحساسة (user وpid وroot وalias وLoadModule وSuexecUserGroup) محظورة وتُفحص تلقائيًا قبل إعادة التحميل.',
    saveDirectives: 'فحص وتطبيق التوجيهات',
    resetDirectives: 'مسح التوجيهات المخصصة',
    resetDirectivesDesc: 'تُحذف توجيهاتك المخصصة ويعمل الموقع بالإعداد القياسي، ولا يمكن التراجع.',
    trafficLimitTitle: 'حدود الاتصالات والسرعة',
    siteConnectionsLabel: 'أقصى اتصالات متزامنة للموقع',
    ipConnectionsLabel: 'أقصى اتصالات لكل عنوان IP',
    rateKbLabel: 'حد السرعة لكل اتصال (ك.ب/ث)',
    denyRulesTitle: 'قواعد منع الامتدادات',
    denyRuleName: 'اسم القاعدة',
    denyRuleDir: 'المجلد',
    denyRuleExt: 'الامتدادات (مفصولة بفاصلة)',
    addDenyRule: 'إضافة قاعدة',
    saveTraffic: 'حفظ قواعد المرور والمنع',
    aliasReadOnlyNotice: 'هذا النطاق اسم مستعار ويرث إعدادات التشغيل والمسار من النطاق الأصل.',
  },
  staging: {
    createCopy: 'إنشاء نسخة تجريبية',
    searchPlaceholder: 'ابحث في النطاقات...',
    stateReady: 'جاهزة',
    stateIncomplete: 'غير مكتملة',
    stateUnknown: 'تحتاج مراجعة',
    stateNone: 'غير منشأة',
    filesCount: 'الملفات المنسوخة',
    promotedAt: 'آخر ترقية',
    reviewAndPromote: 'مراجعة وترقية',
    discard: 'حذف النسخة التجريبية',
    discardTitle: 'حذف النسخة التجريبية',
    discardDesc: 'ينتقل مجلد النسخة التجريبية لهذا النطاق إلى سلة المهملات حيث يمكنك استعادته.',
    reviewTitle: 'مراجعة تغييرات النسخة التجريبية',
    reviewDesc: 'قارن الملفات المعدلة بين النسخة التجريبية والموقع المباشر قبل الترقية.',
    liveFolder: 'المجلد المباشر',
    stagingFolder: 'المجلد التجريبي',
    diffFile: 'مسار الملف',
    diffChange: 'التغيير',
    diffSize: 'الحجم',
    changeAdd: 'مضاف',
    changeUpdate: 'معدّل',
    changeRemove: 'محذوف',
    promoteNote: 'يتغير الموقع المباشر فورًا، وتذهب الملفات المستبدلة إلى سلة المهملات حيث يمكنك استعادتها.',
    promoteAction: 'ترقية إلى المباشر',
    noDiffChanges: 'لا توجد فروقات في الملفات بين النسخة التجريبية والمباشر.',
    copyStarted: 'تم إنشاء النسخة التجريبية',
    promotedSuccess: 'تمت ترقية النسخة التجريبية إلى الموقع المباشر',
    discardedSuccess: 'تم نقل النسخة التجريبية إلى سلة المهملات',
    copyUnfinished: 'لم يكتمل النسخ، افحص النسخة قبل استخدامها',
    promoteUnfinished: (applied, total) => `لم تكتمل الترقية: وصل إلى الموقع المباشر ${applied} من ${total} من الملفات. افحص الموقع المباشر ثم قارن من جديد.`,
    discardUnfinished: 'ربما لم تُحذف النسخة التجريبية بالكامل، افحص مجلدها',
  },
  redirects: {
    tabPathRules: 'إعادة توجيه المسارات',
    tabDomainRedirects: 'إعادة توجيه النطاق',
    addRedirect: 'إضافة إعادة توجيه',
    editRedirect: 'تعديل إعادة توجيه',
    statusCode: 'نوع التوجيه',
    permanent301: '301 دائم',
    temporary302: '302 مؤقت',
    fromPath: 'من المسار',
    fromPathHint: 'بادئة المسار على هذا النطاق (مثل / أو /old-section). يشمل المسارات المتفرعة.',
    toUrl: 'رابط الوجهة',
    toUrlHint: 'رابط كامل يبدأ بـ http:// أو https://.',
    searchPlaceholder: 'ابحث في المسارات أو الروابط...',
    deleteTitle: 'حذف قاعدة إعادة التوجيه',
    deleteDesc: 'يتوقف تحويل الزوار من هذا المسار. لا يمكن التراجع، لكن يمكنك إضافة القاعدة من جديد.',
    unmanagedLinesLabel: 'الأسطر المخصصة المحفوظة',
    engineBlocked: 'تتطلب إعادة توجيه المسارات محرك الويب Apache.',
    domainTargetLabel: 'وجهة إعادة توجيه النطاق بالكامل',
    keepPathLabel: 'الإبقاء على المسار',
    keepPathHint: 'يصل الزائر إلى الصفحة نفسها، بمسارها واستعلامها، في الوجهة. عند الإيقاف: يصل كل زائر إلى رابط الوجهة نفسه.',
    keepPathUrlInvalid: 'للإبقاء على المسار، استخدم رابط وجهة بلا ? أو # أو % أو $.',
    keepsPath: 'يبقي المسار',
    dropsPath: 'يرسل كل الصفحات إلى هذا الرابط',
    clearRedirect: 'إزالة التوجيه',
    saveDomainRedirect: 'حفظ توجيه النطاق',
    inheritedAlias: 'ترث الأسماء المستعارة إعادة التوجيه من النطاق الأصل.',
    rulePathInvalid: 'يجب أن يبدأ المسار بـ / وألا يحتوي على مسافات.',
    ruleUrlInvalid: 'أدخل رابط http:// أو https:// صحيحًا.',
  },
  reverseProxy: {
    tabDomainMode: 'وضع تشغيل النطاق',
    tabPathRules: 'قواعد توجيه المسارات',
    tabProjects: 'مشاريع الوكيل',
    servingMode: 'وضع التشغيل',
    modePhp: 'ملفات PHP من مجلد الجذر',
    modeStatic: 'ملفات ثابتة من مجلد الجذر',
    modeProxy: 'وكيل عكسي',
    upstreamUrl: 'عنوان الخادم الخلفي',
    upstreamHint: 'مثال: http://127.0.0.1:3000 أو مضيف معتمد من المدير.',
    websocketLabel: 'تمرير اتصالات WebSocket',
    websocketDesc: 'تمرير ترويسات Upgrade وConnection للتطبيقات التفاعلية.',
    hostHeaderLabel: 'ترويسة Host',
    hostClient: 'إرسال اسم نطاق الزائر',
    hostUpstream: 'استخدام مضيف الوجهة',
    customHeadersLabel: 'ترويسات الطلب للخادم الخلفي',
    addHeader: 'إضافة ترويسة',
    headerName: 'اسم الترويسة',
    headerValue: 'قيمة الترويسة',
    configureProxy: 'إعداد الوكيل',
    addPathRule: 'إضافة قاعدة مسار',
    pathPrefix: 'بادئة المسار',
    addProject: 'إنشاء مشروع وكيل',
    editProject: 'تعديل مشروع الوكيل',
    projectName: 'اسم المشروع',
    projectDomains: 'النطاقات',
    projectDomainsHint: 'أسماء نطاقات مفصولة بفواصل.',
    projectNote: 'ملاحظة',
    proxyCache: 'تفعيل التخزين المؤقت للوكيل',
    proxyGzip: 'تفعيل ضغط gzip',
    projectSsl: 'تفعيل HTTPS',
    rulesCount: 'القواعد',
    manageRules: 'إدارة القواعد',
    deleteProjectTitle: 'حذف مشروع الوكيل',
    deleteProjectDesc: 'تتوقف عناوين هذا المشروع عن الوصول إلى خدمته، ويُحذف توجيهه. لا يمكن التراجع.',
    deleteRuleTitle: 'حذف قاعدة الوكيل',
    deleteRuleDesc: 'يتوقف هذا العنوان عن الوصول إلى خدمته. لا يمكن التراجع، لكن يمكنك إضافة القاعدة من جديد.',
    hasAliasesBlocked: 'لا يمكن تغيير وضع التشغيل مباشرة للنطاقات التي تملك أسماء مستعارة.',
    hasRedirectBlocked: 'أزل إعادة توجيه النطاق أولًا قبل تفعيل الوكيل العكسي.',
  },
  zoneEditor: {
    zoneLabel: 'منطقة DNS',
    addRecord: 'إضافة سجل',
    editRecord: 'تعديل سجل',
    createZone: 'تهيئة المنطقة',
    deleteZone: 'حذف المنطقة',
    deleteZoneTitle: 'حذف منطقة DNS',
    deleteZoneDesc: 'تُحذف جميع سجلات DNS لهذه المنطقة، ويتعذر الوصول إلى موقعها وبريدها. لا يمكن التراجع.',
    deleteRecordTitle: 'حذف سجل DNS',
    deleteRecordDesc: 'يُزال السجل من المنطقة فورًا، ويمكنك التراجع بعد الحذف مباشرة.',
    recordName: 'اسم السجل',
    recordNameHint: 'استخدم @ لجذر المنطقة، أو * للشامل، أو اسمًا نسبيًا مثل www أو _dmarc.',
    recordType: 'نوع السجل',
    ttlSeconds: 'TTL (بالثواني)',
    priority: 'الأولوية',
    recordValue: 'قيمة السجل',
    serialLabel: 'الرقم التسلسلي SOA',
    filterAll: 'كل الأنواع',
    searchPlaceholder: 'ابحث في أسماء السجلات أو القيم...',
    invalidName: 'استخدم أحرفًا صغيرة أو @ أو * بدون مسافات.',
    invalidTtl: 'يجب أن يكون TTL عددًا صحيحًا بين 0 و2147483647.',
    invalidPriority: 'الأولوية مطلوبة بين 0 و65535 لسجلات MX وSRV.',
    invalidIpv4: 'أدخل عنوان IPv4 صحيحًا.',
    invalidIpv6: 'أدخل عنوان IPv6 صحيحًا.',
    invalidHost: 'أدخل اسم مضيف صحيحًا.',
    invalidValue: 'قيمة السجل مطلوبة.',
    emptyZoneDesc: 'أضف أول سجل DNS إلى هذه المنطقة.',
    uncreatedZoneTitle: 'لم تُنشأ منطقة DNS بعد',
    uncreatedZoneDesc: 'أضف سجلًا أو هيّئ المنطقة لإدارة سجلات DNS لهذا النطاق.',
  },
  dynamicDns: {
    createHostname: 'إنشاء اسم مضيف',
    searchPlaceholder: 'ابحث في أسماء المضيفين الديناميكية...',
    hostname: 'اسم المضيف',
    zone: 'منطقة DNS',
    recordType: 'نوع السجل',
    description: 'الوصف',
    lastChanged: 'آخر تحديث',
    pendingPublish: 'بانتظار النشر',
    activeState: 'جاهز',
    updateUrl: 'رابط التحديث',
    rotateSecret: 'تدوير الرمز',
    rotateTitle: 'تدوير رمز DNS الديناميكي',
    rotateDesc: 'إصدار رمز سري جديد فورًا. تتوقف إعدادات الموجه أو ddclient القديمة عن العمل، ولا يمكن إعادة الرمز القديم.',
    deleteTitle: 'حذف اسم مضيف DNS الديناميكي',
    deleteDesc: 'لن يتمكن الموجه من تحديث اسم المضيف هذا، ويبقى سجل DNS كما هو. لا يمكن التراجع.',
    issuedTitle: 'بيانات DNS الديناميكي جاهزة',
    issuedWarning: 'احفظ هذا الرمز الآن؛ يُعرض مرة واحدة ولا يمكن استرجاعه لاحقًا.',
    credentialId: 'معرف التحديث',
    credentialSecret: 'الرمز السري لمرة واحدة',
    updateUrlLabel: 'رابط تحديث dyndns2',
    curlExampleLabel: 'معاينة أمر التحديث',
    endpointNote: 'استخدم مصادقة HTTP Basic بمعرف التحديث والرمز السري عبر HTTPS.',
    invalidHostname: 'أدخل اسم مضيف بأحرف صغيرة داخل منطقة DNS المحددة.',
  },
  cloudflare: {
    linked: 'مرتبط',
    notLinked: 'غير مرتبط',
    zoneId: 'معرف المنطقة',
    purgeCache: 'مسح التخزين المؤقت',
    purgeSuccess: 'تم قبول طلب مسح التخزين المؤقت على Cloudflare',
    inspectZone: 'فحص المنطقة',
    zoneDetailsTitle: 'مقارنة المنطقة',
    zoneStatus: 'حالة المنطقة',
    sslMode: 'وضع SSL/TLS',
    nameservers: 'خوادم أسماء Cloudflare',
    observedAt: 'تاريخ الفحص',
    paused: 'متوقف مؤقتًا',
    truncatedNotice: 'عرض أول 500 سجل من Cloudflare.',
    recordName: 'اسم السجل',
    localRecords: 'المنطقة المحلية',
    cloudflareRecords: 'Cloudflare',
    proxied: 'عبر الوكيل',
    stateMatch: 'متطابق',
    stateDiffers: 'مختلف',
    stateMissingRemote: 'مفقود لدى Cloudflare',
    stateOnlyRemote: 'لدى Cloudflare فقط',
    notLinkedHint: 'يتم ربط المناطق عبر مدير الخادم.',
    searchPlaceholder: 'ابحث في النطاقات أو معرفات المناطق...',
  },
  sitePublisher: {
    stepSite: 'اختيار الموقع',
    stepTemplate: 'القالب والمحتوى',
    stepPreview: 'المعاينة والنشر',
    docRootPath: 'المسار المخدوم',
    recoveryStatus: 'حالة الاستعادة',
    backupCreated: 'تاريخ النسخة الاحتياطية',
    indexFilesTitle: 'ملفات الفهرس الحالية',
    fileName: 'الملف',
    fileState: 'الحالة',
    fileSize: 'الحجم',
    filePresent: 'موجود',
    fileMissing: 'غير موجود',
    restoreBackup: 'استعادة النسخة الاحتياطية',
    restoreTitle: 'استعادة ملفات الفهرس السابقة',
    restoreDesc: 'تنتقل الصفحة المنشورة إلى سلة المهملات وتعود ملفات الفهرس التي حلّت محلها.',
    templateLabel: 'القالب',
    tplComingSoon: 'قريبًا',
    tplComingSoonDesc: 'صفحة إعلان إطلاق أنيقة مع بيانات التواصل.',
    tplMaintenance: 'تحت الصيانة',
    tplMaintenanceDesc: 'إشعار صيانة مؤقت للزوار.',
    tplBusinessCard: 'بطاقة أعمال',
    tplBusinessCardDesc: 'صفحة تعريفية مختصرة وبيانات تواصل.',
    pageLanguage: 'لغة الصفحة',
    langEn: 'الإنجليزية (LTR)',
    langAr: 'العربية (RTL)',
    pageTitle: 'العنوان',
    pageMessage: 'الرسالة',
    contactEmail: 'البريد الإلكتروني للتواصل',
    contactPhone: 'رقم الهاتف للتواصل',
    generatePreview: 'إنشاء معاينة',
    previewTitle: 'معاينة الصفحة المنشأة',
    previewEmpty: 'أنشئ معاينة لفحص الصفحة الثابتة قبل النشر.',
    publishNow: 'نشر الصفحة الثابتة',
    publishedToast: 'تم نشر الصفحة الثابتة',
    rolledBackToast: 'تمت استعادة ملفات الفهرس السابقة',
    recoveryNone: 'لا توجد نسخة بعد',
    recoveryPrepared: 'نسخة مهيأة',
    recoveryPublished: 'تم النشر',
    recoveryRestored: 'تمت الاستعادة',
    dryRunArchive: 'أرشفة كامل مجلد الجذر لمدة 30 يومًا قبل تعديل الملفات',
    dryRunWriteIndex: 'كتابة index.html الثابت وإزالة ملفات الفهرس المتعارضة',
    noEligibleDomains: 'لا توجد نطاقات نشطة قائمة على الملفات مؤهلة لناشر المواقع.',
  },
}

const DICTIONARIES: Record<LocaleCode, DomainCopy> = {
  en: EN_COPY,
  ar: AR_COPY,
}

export function useDomainCopy() {
  const { locale, dir } = useI18n()
  return {
    locale,
    dir,
    copy: DICTIONARIES[locale],
  }
}
