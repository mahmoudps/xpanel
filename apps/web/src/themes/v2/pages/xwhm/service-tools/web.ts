import { effectiveServerWebSettings, suggestedWorkerFields } from '@xpanel/core'
import { formatDisplayDateTime } from '../../../../../display-format.ts'
import { actions, button, context, esc, facts, field, fields, note, page, section, split, status, table, technical, type WhmDataPageInput } from '../software/common.ts'
import { whmStoredFacts } from '../stored-facts.ts'
import { kpiCard } from '../../../components/kpi-card.ts'

export function renderV2WhmWebServer(input: WhmDataPageInput): string {
  const { t, canRead, canManage } = context(input)
  // A read-only page still shows the saved settings file, disabled.
  const saved = canRead || whmStoredFacts(input, input.dataAuthority ?? {}, ['server-settings-edit']) ? input.serverSettings : undefined, suggested = canRead ? suggestedWorkerFields(input.hostSample) : null

  const unread = '—'
  const snapshot = note(t(msgctxt('theme:v2', 'Saved configuration when this page opened. Reload after changes to refresh this reference.')))
  const engineName = saved ? saved.engine === 'apache' ? 'Apache' : 'OpenLiteSpeed' : unread
  const runtime = t(msgid('Pending'))
  const discoveredPhp = [...new Set([
    ...(input.services ?? []).map(service => /^php[-_]?(\d+\.\d+)/i.exec(service.name)?.[1] ?? /^php[-_]?(\d+\.\d+)/i.exec(service.unit)?.[1]).filter((value): value is string => Boolean(value)),
    ...(input.domains ?? []).map(domain => domain.php?.version).filter((value): value is string => Boolean(value)),
  ])].sort()
  const stackPhpOptions = discoveredPhp.length ? discoveredPhp : ['8.2', '8.3', '8.4']
  const kpis = `<div class="v2-kpi-row" data-whm-web-kpis>${([
    ['engine', t(msgctxt('theme:v2', 'Saved engine')), engineName, 'server'],
    ['mpm', 'Apache MPM', saved?.apacheMpm ?? unread, 'layers'],
    ['port', t(msgctxt('theme:v2', 'Saved HTTP port')), saved ? String(saved.backendPort) : unread, 'globe'],
    ['generations', t(msgctxt('theme:v2', 'Config generations')), canRead && input.generations !== undefined ? String(input.generations.length) : unread, 'code'],
  ] as const).map(([key, label, value, icon]) => kpiCard({ label, value, icon, headingLevel: 2, valueHooks: { 'data-whm-web-kpi': key }, note: t(msgctxt('theme:v2', 'Saved configuration')) })).join('')}</div>`
  const hops = [
    { name: 'Nginx', via: 'HTTP / TLS', role: t(msgctxt('theme:v2', 'Edge and reverse proxy')), detail: t(msgctxt('theme:v2', 'The intended edge forwards site requests to the loopback backend. Public listeners and generated configuration are unverified here.')), value: runtime },
    { name: engineName, via: 'proxy_pass', role: t(msgctxt('theme:v2', 'Saved backend engine')), detail: saved?.engine === 'apache' ? t(msgctxt('theme:v2', 'Saved Apache MPM: {mpm}. The saved choice does not verify the identity of a serving process.'), { mpm: saved.apacheMpm }) : saved?.engine === 'openlitespeed' ? t(msgctxt('theme:v2', 'OpenLiteSpeed is the saved engine. Its listener and per-site execution identity are unverified here.')) : t(msgid('Pending')), value: saved ? `127.0.0.1:${saved.backendPort}` : unread },
    { name: t(msgctxt('theme:v2', 'Site application')), via: t(msgctxt('theme:v2', 'Per-site handler')), role: t(msgctxt('theme:v2', 'Account execution boundary')), detail: t(msgctxt('theme:v2', 'The domain handler, PHP pool or application process, account UID and served response require separate runtime evidence.')), value: runtime },
  ]
  const architecture = section('web-flow', t(msgctxt('theme:v2', 'Request flow')), snapshot
    + `<ol class="v2-whm-web__flow" aria-label="${esc(t(msgctxt('theme:v2', 'Request path')))}" data-whm-web-flow>${hops.map((hop, index) => `<li class="v2-whm-web__hop" data-whm-web-hop><span class="v2-whm-web__via"><bdi dir="ltr">${esc(hop.via)}</bdi>${index ? '<span aria-hidden="true" class="v2-whm-web__arrow">→</span>' : ''}</span><h3>${esc(hop.name)}</h3><span class="v2-whm-web__state"><svg aria-hidden="true" width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><circle cx="12" cy="12" r="9"></circle><path d="M12 8v4l2 2"></path></svg>${esc(runtime)}</span><strong>${esc(hop.role)}</strong><p>${esc(hop.detail)}</p>${hop.value === runtime || hop.value === unread ? `<span class="v2-muted">${esc(hop.value)}</span>` : `<bdi class="v2-mono" dir="ltr">${esc(hop.value)}</bdi>`}</li>`).join('')}</ol>`
    + actions(`<a class="v2-btn" href="/whm/services">${esc(t(msgctxt('theme:v2', 'Manage services')))}</a>`), { 'data-whm-detail-section': 'web-flow', 'data-whm-web-snapshot': 'page-load' })
  const proxyCode = saved ? `location / {
    proxy_pass http://127.0.0.1:${saved.backendPort};
    proxy_set_header Host $host;
    proxy_set_header X-Real-IP $remote_addr;
    proxy_set_header X-Forwarded-For $remote_addr;
    proxy_set_header Forwarded "";
    proxy_set_header X-Forwarded-Proto $scheme;
    proxy_set_header X-Forwarded-Host $host;
    proxy_set_header X-Forwarded-Port $server_port;
    proxy_set_header Proxy "";
}` : t(msgid('Pending'))
  const proxy = section('web-proxy', t(msgctxt('theme:v2', 'Proxy configuration reference')), note(t(msgctxt('theme:v2', 'Illustrative proxy block using the page-load saved HTTP port. This is not a read of a generated file or a verified listener.')))
    + `<pre class="v2-whm-web__code v2-mono" role="region" tabindex="0" aria-labelledby="v2-whm-data-web-proxy" dir="ltr" data-whm-web-proxy-reference data-state="${saved ? 'saved' : 'unread'}"><code>${esc(proxyCode)}</code></pre>`
    + note(t(msgctxt('theme:v2', 'Forwarded client headers are overwritten at the edge. The complete generated configuration includes additional guarded directives.'))), { 'data-whm-detail-section': 'web-proxy', 'data-whm-web-snapshot': 'page-load' })
  const snapshotRows: readonly (readonly [string, string | number | boolean | undefined])[] = [
    ['engine', saved?.engine], ['apacheMpm', saved?.apacheMpm], ['backendPort', saved?.backendPort], ['backendTlsPort', saved?.backendTlsPort],
    ['worker_processes', saved?.nginx.workerProcesses], ['worker_connections', saved?.nginx.workerConnections], ['worker_rlimit_nofile', saved?.nginx.workerRlimitNofile], ['multi_accept', saved?.nginx.multiAccept], ['keepalive_timeout', saved?.nginx.keepaliveTimeoutSec],
    ['StartServers', saved?.apache.startServers], ['MinSpareServers', saved?.apache.minSpareServers], ['MaxSpareServers', saved?.apache.maxSpareServers], ['MaxRequestWorkers', saved?.apache.maxRequestWorkers], ['ServerLimit', saved?.apache.serverLimit], ['MaxConnectionsPerChild', saved?.apache.maxConnectionsPerChild],
  ]
  const comparison = section('web-comparison', t(msgctxt('theme:v2', 'Changes from defaults')), snapshot
    + note(t(msgctxt('theme:v2', 'A host-specific default baseline has not been supplied. Saved values are not proof of active configuration; draft differences appear in Pending change.')))
    + `<div class="v2-whm-data__scroll v2-whm-web__comparison" role="region" tabindex="0" aria-label="${esc(t(msgctxt('theme:v2', 'Saved configuration comparison')))}"><table><caption class="v2-sr">${esc(t(msgctxt('theme:v2', 'Saved configuration comparison')))}</caption><thead><tr>${[t(msgctxt('theme:v2', 'Setting')), t(msgctxt('theme:v2', 'Default baseline')), t(msgctxt('theme:v2', 'Saved configuration')), t(msgctxt('theme:v2', 'Proposed')), t(msgid('State'))].map(label => `<th scope="col">${esc(label)}</th>`).join('')}</tr></thead><tbody>${snapshotRows.map(([key, value]) => `<tr><th scope="row">${technical(key)}</th><td>${esc(unread)}</td><td data-whm-web-snapshot-setting="${esc(key)}">${value === undefined ? esc(unread) : technical(typeof value === 'boolean' ? value ? 'on' : 'off' : value)}</td><td>${esc(t(msgctxt('theme:v2', 'Not reviewed')))}</td><td>${esc(value === undefined ? unread : t(msgctxt('theme:v2', 'Saved configuration')))}</td></tr>`).join('')}</tbody></table></div>`, { 'data-whm-detail-section': 'web-comparison', 'data-whm-web-snapshot': 'page-load' })
  const gate = section('web-test-gate', t(msgctxt('theme:v2', 'Test gate')), note(t(msgctxt('theme:v2', 'Required change workflow. No step is marked passed by this explanatory reference.')))
    + `<ol class="v2-whm-data__list" data-whm-web-test-gate>${[
      t(msgctxt('theme:v2', 'Read the complete saved settings and review the draft difference.')),
      t(msgctxt('theme:v2', 'Validate the candidate and test syntax before applying.')),
      t(msgctxt('theme:v2', 'Read the actual reconcile result and resulting generation.')),
    ].map(label => `<li>${esc(label)}</li>`).join('')}</ol>`, { 'data-whm-detail-section': 'web-test-gate' })

  // Page-load state is authoritative: whm-web-server-client.ts restores each control to it after a read. Same rule as the classic form: closed only when the caller cannot manage.
  const locked = !canManage
  // Radio choice cards: whm-web-server-client.ts reads a radio group by its checked choice. Without a saved read no card is checked and the group stays closed.
  const choiceCards = (name: 'engine' | 'apacheMpm', legend: string, savedValue: string | undefined, items: readonly (readonly [string, string, string, boolean?])[]) => `<fieldset class="v2-whm-web__choice-group"><legend>${esc(legend)}</legend><div class="v2-whm-web__choices">${items.map(([value, label, help, refused]) => `<label class="v2-whm-web__choice"><input type="radio" name="${name}" value="${esc(value)}"${savedValue === value ? ' checked' : ''}${locked || !saved || refused ? ' disabled' : ''}><span class="v2-whm-web__choice-text"><span class="v2-whm-web__choice-head"><strong><bdi dir="ltr">${esc(label)}</bdi></strong>${savedValue === value ? `<span class="v2-pill v2-pill--ok"><span class="v2-pill__dot" aria-hidden="true"></span>${esc(t(msgid('Saved')))}</span>` : ''}</span><span class="v2-muted">${esc(help)}</span></span></label>`).join('')}</div>${saved ? '' : note(t(msgid('Pending')))}</fieldset>`
  const engine = choiceCards('engine', t(msgctxt('theme:v2', 'Engine')), saved?.engine, [
    ['apache', 'Apache', t(msgctxt('theme:v2', 'Behind the Nginx edge. Every request passes Apache, so .htaccess works.'))],
    ['openlitespeed', 'OpenLiteSpeed', t(msgctxt('theme:v2', 'Alternative engine for the whole server. Installing does not switch engines.'))]])
  const mpm = choiceCards('apacheMpm', 'Apache MPM', saved?.apacheMpm, [
    ['itk', 'mpm-itk', t(msgctxt('theme:v2', 'The child serving a site switches to its account before reading a file.'))],
    ['prefork', 'prefork', t(msgid('prefork · refused: no account isolation')), true]])
  const numeric = (name: string, label: string, value: string | number | undefined, min = 0, max?: number) => field(`v2-web-${name.replaceAll('.', '-')}`, label, { kind: 'input', type: 'number', name, dir: 'ltr', disabled: locked, value: value === undefined ? '' : String(value), min, ...(max === undefined ? {} : { max }), step: 1 })
  const nginx = fields(field('v2-web-worker-processes', 'worker_processes', { kind: 'input', name: 'nginx.workerProcesses', dir: 'ltr', disabled: locked, value: saved ? String(saved.nginx.workerProcesses) : '' }) + numeric('nginx.workerConnections', 'worker_connections', saved?.nginx.workerConnections, 1) + numeric('nginx.workerRlimitNofile', 'worker_rlimit_nofile', saved?.nginx.workerRlimitNofile, 1) + numeric('nginx.keepaliveTimeoutSec', t(msgctxt('theme:v2', 'keepalive_timeout (seconds)')), saved?.nginx.keepaliveTimeoutSec))
  const multi = `<label class="v2-whm-data__check"><input type="checkbox" name="nginx.multiAccept"${locked || !saved ? ' disabled' : ''}${saved?.nginx.multiAccept ? ' checked' : ''}><span>multi_accept</span></label>`
  const apache = fields((['startServers', 'minSpareServers', 'maxSpareServers', 'maxRequestWorkers', 'serverLimit', 'maxConnectionsPerChild'] as const).map(key => numeric(`apache.${key}`, { startServers: 'StartServers', minSpareServers: 'MinSpareServers', maxSpareServers: 'MaxSpareServers', maxRequestWorkers: 'MaxRequestWorkers', serverLimit: 'ServerLimit', maxConnectionsPerChild: 'MaxConnectionsPerChild' }[key], saved?.apache[key])).join(''))
  const controls = note(t(msgctxt('theme:v2', 'One engine serves the whole server, never one per site.'))) + `<div class="v2-whm-web__choice-groups">${engine}${mpm}</div>` + fields(numeric('backendPort', t(msgctxt('theme:v2', 'Backend HTTP port')), saved?.backendPort, 1, 65535) + numeric('backendTlsPort', t(msgctxt('theme:v2', 'Backend TLS port')), saved?.backendTlsPort, 1, 65535)) + `<h3>${esc(t(msgctxt('theme:v2', 'Nginx edge')))}</h3>` + actions(button(t(msgctxt('theme:v2', 'Use suggested values')), { 'data-server-settings-suggest': suggested ?? '' }, !canManage || !saved || !suggested)) + nginx + multi + `<h3>${esc(t(msgctxt('theme:v2', 'Apache workers')))}</h3>` + apache + `<label class="v2-whm-data__check"><input type="checkbox" name="apache.unlimitedChildLifetime" data-web-unlimited-child="true"${locked ? ' disabled' : ''}${saved && saved.apache.maxConnectionsPerChild === 0 ? ' checked' : ''}><span>${esc(t(msgctxt('theme:v2', 'Unlimited child lifetime')))}</span></label>` + note(t(msgctxt('theme:v2', 'MaxConnectionsPerChild = 0 keeps a child until it exits for another reason.'))) + `<div class="v2-whm-data__actions"><button class="v2-btn v2-btn--primary" type="submit"${locked ? ' disabled' : ''}>${esc(t(msgctxt('theme:v2', 'Test and apply')))}</button></div>` + status('', { 'data-whm-operation-status': true, 'data-server-settings-status': true }, true)
  const form = canManage ? `<form data-server-settings-form>${controls}</form>` : `<div class="v2-whm-data__stack" data-whm-readonly-fields>${controls.replace('type="submit"', 'type="button"')}</div>`
  const readback = `<div class="v2-whm-data__stack" data-whm-web-readback data-web-can-read="${canRead}" data-web-can-rollback="${canManage}">${actions(button(t(msgctxt('theme:v2', 'Read saved and observed state')), { 'data-whm-web-refresh': true }, !canRead))}${status(t(msgid('Pending')), { 'data-whm-web-status': true })}<dl class="v2-whm-data__facts"><div><dt>${esc(t(msgctxt('theme:v2', 'Saved engine')))}</dt><dd data-whm-web-engine>—</dd></div><div><dt>${esc(t(msgctxt('theme:v2', 'Active generation')))}</dt><dd data-whm-web-current>—</dd></div></dl>${table(t, t(msgctxt('theme:v2', 'Observed web services')), [msgid('Service'), msgid('Unit'), msgctxt('theme:v2', 'Observed state')], { 'data-whm-web-services': true })}${note(t(msgctxt('theme:v2', 'Saved engine and active services do not verify served requests, listener ownership, account UID or application health.')))}</div>`
  const generations = canRead && input.generations !== undefined ? `<div class="v2-whm-data__scroll" tabindex="0" role="region" aria-label="${esc(t(msgctxt('theme:v2', 'Config generations')))}"><table><thead><tr>${[msgctxt('theme:v2', 'Generation'), msgid('Time'), msgid('State'), msgid('Files')].map(label => `<th scope="col">${esc(t(label))}</th>`).join('')}</tr></thead><tbody>${input.generations.map(row => `<tr><td>${technical(row.generationId)}</td><td>${technical(formatDisplayDateTime(row.at))}</td><td>${esc(row.status)}</td><td>${technical(row.filesCount)}</td></tr>`).join('') || `<tr><td colspan="4">${esc(t(msgctxt('theme:v2', 'No configuration generations were returned.')))}</td></tr>`}</tbody></table></div>` : table(t, t(msgctxt('theme:v2', 'Config generations')), [msgctxt('theme:v2', 'Generation'), msgid('Time'), msgid('State'), msgid('Files')], {})
  // Global Configuration, DirectoryIndex Priority, Memory Usage Restrictions, Compression and the Include Editor (ServerSettings.web).
  const w = saved ? effectiveServerWebSettings(saved) : undefined
  const off = !canManage || !w
  const number = (name: string, label: string, value: number | null | undefined, min: number, max: number, help?: string) => field(`v2-web-${name.replaceAll('.', '-')}`, label, { kind: 'input', type: 'number', name, dir: 'ltr', disabled: off, value: value === null || value === undefined ? '' : String(value), min, max, step: 1 }, help)
  const text = (name: string, label: string, value: string | undefined, help: string, rows = 4) => field(`v2-web-${name.replaceAll('.', '-')}`, label, { kind: 'textarea', name, dir: 'ltr', mono: true, disabled: off, value: value ?? '', rows }, help)
  const box = (name: string, value: string, label: string, checked: boolean | undefined) => `<label class="v2-whm-data__check"><input type="checkbox" name="${esc(name)}" value="${esc(value)}"${checked ? ' checked' : ''}${off ? ' disabled' : ''}><span>${esc(label)}</span></label>`
  const directives = `<${off ? 'div' : 'form'} class="v2-whm-data__stack" data-web-directives-form data-web-directives-can-read="${!off}" data-web-directives-can-manage="${!off}">`
    + `<h3>${esc(t(msgid('Global configuration')))}</h3>` + fields(number('web.timeoutSec', t(msgid('Request timeout, seconds')), w?.timeoutSec, 1, 3600, t(msgid('Apache Timeout and the nginx proxy read and send timeouts.')))
      + number('web.clientMaxBodyMb', 'client_max_body_size (MB)', w?.clientMaxBodyMb, 1, 10240, t(msgid('Largest upload any site accepts. PHP upload_max_filesize cannot exceed it.')))
      + field('v2-web-tls-ciphers', t(msgid('TLS 1.2 cipher list')), { kind: 'input', name: 'web.tlsCiphers', dir: 'ltr', mono: true, disabled: off, value: w?.tlsCiphers ?? '' }, t(msgid('OpenSSL cipher list for TLS 1.2; TLS 1.3 uses its own suites.')))
      + `<fieldset><legend>${esc(t(msgid('TLS protocols')))}</legend>${box('web.tlsProtocols', 'TLSv1.2', 'TLS 1.2', w?.tlsProtocols.includes('TLSv1.2'))}${box('web.tlsProtocols', 'TLSv1.3', 'TLS 1.3', w?.tlsProtocols.includes('TLSv1.3'))}</fieldset>`)
    + `<h3>${esc(t(msgid('Compression')))}</h3>` + fields(box('web.gzip.enabled', 'on', t(msgid('Compress text responses with gzip')), w?.gzip.enabled) + number('web.gzip.level', t(msgid('Compression level')), w?.gzip.level, 1, 9, t(msgid('1 is fastest; 9 is smallest and uses the most CPU.'))))
    + `<h3>DirectoryIndex</h3>` + text('web.directoryIndex', t(msgid('Index files, highest priority first')), w?.directoryIndex.join('\n'), t(msgid('One file name per line. A site’s own index files take precedence.')))
    + `<h3>${esc(t(msgid('Memory usage restrictions')))}</h3>` + fields(number('web.rlimitMemMb', 'RLimitMEM (MB)', w?.rlimitMemMb, 1, 1048576, t(msgid('Per process Apache starts, such as CGI. Leave empty for no limit. PHP-FPM pools use the account limits.'))) + number('web.rlimitCpuSec', t(msgid('RLimitCPU, seconds')), w?.rlimitCpuSec, 1, 86400, t(msgid('Leave empty for no limit.'))))
    + `<h3>${esc(t(msgid('Include Editor')))}</h3>` + note(t(msgid('Directives are added at fixed points of the generated configuration. Each change is tested with nginx -t and apachectl configtest before any reload; a failed test keeps the previous directives.')))
    + text('web.includes.apachePreMain', t(msgid('Apache, before the main configuration')), w?.includes.apachePreMain, t(msgid('Before the panel’s global Apache directives.')))
    + text('web.includes.apachePreVhost', t(msgid('Apache, before the virtual hosts')), w?.includes.apachePreVhost, t(msgid('After the global directives, before the first virtual host.')))
    + text('web.includes.apachePostVhost', t(msgid('Apache, after the virtual hosts')), w?.includes.apachePostVhost, t(msgid('In a file read after every account virtual host.')))
    + text('web.includes.nginxHttp', t(msgid('Nginx, in the http block')), w?.includes.nginxHttp, t(msgid('Before the site server blocks.')))
    + `<div class="v2-whm-data__actions"><button class="v2-btn v2-btn--primary" type="${off ? 'button' : 'submit'}"${off ? ' disabled' : ''}>${esc(t(msgctxt('theme:v2', 'Test and apply')))}</button></div>` + status('', { 'data-web-directives-status': true }, true)
    + `</${off ? 'div' : 'form'}>`
  const stackModuleCheckboxes = ([
    ['mod_rewrite', 'mod_rewrite'],
    ['mod_ssl', 'mod_ssl'],
    ['mod_headers', 'mod_headers'],
    ['mod_proxy_fcgi', 'mod_proxy_fcgi'],
    ['mod_remoteip', 'mod_remoteip'],
    ['mod_security2', 'mod_security2'],
    ['mod_evasive', 'mod_evasive'],
  ] as const).map(([val, label]) => `<label class="v2-whm-data__check"><input type="checkbox" name="webStackModule" value="${esc(val)}" data-web-stack-module="true"${locked ? ' disabled' : ''}${val !== 'mod_security2' && val !== 'mod_evasive' ? ' checked' : ''}><span><bdi dir="ltr">${esc(label)}</bdi></span></label>`).join('')
  const stackPhpCheckboxes = stackPhpOptions.map((ver, index) => `<label class="v2-whm-data__check"><input type="checkbox" name="webStackPhp" value="${esc(ver)}" data-web-stack-php="true"${locked ? ' disabled' : ''}${ver === '8.3' || (!stackPhpOptions.includes('8.3') && index === 0) ? ' checked' : ''}><span><bdi dir="ltr">PHP ${esc(ver)}</bdi></span></label>`).join('')
  const webStackBuilder = section('web-stack-builder', t(msgid('Web Stack Builder')), `<div class="v2-whm-data__stack" data-web-stack-builder data-web-stack-can-read="${canRead}" data-web-stack-can-manage="${canManage}">`
    + actions(button(t(msgid('Read web stack')), { 'data-web-stack-refresh': true }, !canRead))
    + status(t(msgid('Pending')), { 'data-web-stack-status': true })
    + `<dl class="v2-whm-data__facts"><div><dt>${esc(t(msgid('Active engine')))}</dt><dd data-web-stack-active-engine>${saved ? technical(saved.engine) : esc(unread)}</dd></div><div><dt>${esc(t(msgid('Apache MPM')))}</dt><dd data-web-stack-active-mpm>${saved ? technical(saved.apacheMpm === 'itk' ? 'mpm_itk' : saved.apacheMpm) : esc(unread)}</dd></div><div><dt>${esc(t(msgid('Process isolation')))}</dt><dd data-web-stack-isolation>${esc(t(msgid('Enforced (mpm_itk)')))}</dd></div><div><dt>${esc(t(msgid('Stack revision')))}</dt><dd data-web-stack-revision>${esc(unread)}</dd></div></dl>`
    + fields(
      field('whm-web-stack-profile', t(msgid('Web stack profile')), {
        kind: 'select', name: 'webStackProfile', dir: 'ltr', disabled: locked, hooks: { 'data-web-stack-profile': true },
        options: [
          { value: 'apache-itk-fpm', label: 'Nginx Edge + Apache mpm_itk + PHP-FPM', selected: !saved || saved.engine === 'apache' },
          { value: 'apache-itk-hardened', label: 'Nginx Edge + Hardened Apache mpm_itk + PHP-FPM' },
          { value: 'openlitespeed-lsphp', label: 'Nginx Edge + OpenLiteSpeed + LSPHP', selected: saved?.engine === 'openlitespeed' },
        ],
      })
      + field('whm-web-stack-mpm', t(msgid('Apache MPM isolation policy')), {
        kind: 'select', name: 'webStackMpm', dir: 'ltr', disabled: locked, hooks: { 'data-web-stack-mpm': true },
        options: [{ value: 'itk', label: 'mpm_itk', selected: true }],
      }),
    )
    + note(t(msgid('Per-account process isolation via mpm_itk is mandatory. Non-isolated MPMs (prefork, worker) and multi-MPM combinations are refused.')))
    + `<fieldset><legend>${esc(t(msgid('Apache modules')))}</legend><div class="v2-whm-data__fields">${stackModuleCheckboxes}</div></fieldset>`
    + `<fieldset><legend>${esc(t(msgid('PHP versions')))}</legend><div class="v2-whm-data__fields">${stackPhpCheckboxes}</div></fieldset>`
    + actions(button(t(msgid('Preview web stack')), { 'data-web-stack-preview': true }, locked) + button(t(msgid('Test and apply stack')), { 'data-web-stack-apply': true }, locked, true))
    + `<pre class="v2-whm-web__code v2-mono" role="region" tabindex="0" aria-label="${esc(t(msgid('Web stack configuration preview')))}" dir="ltr" data-web-stack-preview-output><code>${esc(unread)}</code></pre>`
    + `</div>`, { 'data-whm-detail-section': 'web-stack-builder' })
  const olsActions = [
    ['start', msgid('Start')],
    ['stop', msgid('Stop')],
    ['restart', msgid('Restart')],
    ['enable', msgid('Enable at boot')],
    ['disable', msgid('Disable at boot')],
  ] as const
  const openLiteSpeedManager = section('openlitespeed-manager', t(msgid('OpenLiteSpeed Manager')), `<div class="v2-whm-data__stack" data-ols-manager data-ols-can-read="${canRead}" data-ols-can-manage="${canManage}">`
    + actions(button(t(msgid('Read OpenLiteSpeed status')), { 'data-ols-refresh': true }, !canRead) + button(t(msgid('Toggle configuration editor')), { 'data-ols-config-toggle': true }, !canRead))
    + status(t(msgid('Pending')), { 'data-ols-status': true })
    + `<dl class="v2-whm-data__facts"><div><dt>${esc(t(msgid('Service state')))}</dt><dd data-ols-state>${esc(unread)}</dd></div><div><dt>${esc(t(msgid('Service unit')))}</dt><dd data-ols-unit>${esc(unread)}</dd></div><div><dt>${esc(t(msgid('Configuration path')))}</dt><dd><bdi class="v2-mono" dir="ltr" data-ols-config-path>/usr/local/lsws/conf/httpd_config.conf</bdi></dd></div><div><dt>${esc(t(msgid('Config revision')))}</dt><dd data-ols-revision>${esc(unread)}</dd></div></dl>`
    + actions(olsActions.map(([act, label]) => button(t(label), { 'data-ols-action': act }, locked)).join(''))
    + `<div class="v2-whm-data__stack" data-ols-config-editor hidden>`
    + field('whm-ols-config-text', 'httpd_config.conf', { kind: 'textarea', name: 'olsConfigText', dir: 'ltr', mono: true, disabled: locked, rows: 10, value: '', hooks: { 'data-ols-config-text': true } }, t(msgid('Directives are validated before apply. Shell metacharacters and out-of-root includes are rejected, and a failed restart restores the previous file.')))
    + actions(button(t(msgid('Preview OpenLiteSpeed config')), { 'data-ols-config-preview': true }, locked) + button(t(msgid('Apply OpenLiteSpeed config')), { 'data-ols-config-apply': true }, locked, true))
    + field('whm-ols-backup-select', t(msgid('Configuration backup to restore')), { kind: 'select', name: 'olsBackupId', dir: 'ltr', disabled: locked, hooks: { 'data-ols-backup-select': true }, options: [{ value: 'latest', label: t(msgid('No saved backups')), selected: true }] })
    + actions(button(t(msgid('Rollback configuration')), { 'data-ols-config-rollback': true }, locked))
    + `<pre class="v2-whm-web__code v2-mono" role="region" tabindex="0" aria-label="${esc(t(msgid('OpenLiteSpeed preview output')))}" dir="ltr" data-ols-preview-output><code>${esc(unread)}</code></pre>`
    + `</div>`
    + `<pre class="v2-whm-web__code v2-mono" role="region" tabindex="0" aria-label="${esc(t(msgid('OpenLiteSpeed error log tail')))}" dir="ltr" data-ols-log-tail><code>${esc(unread)}</code></pre>`
    + `</div>`, { 'data-whm-detail-section': 'openlitespeed-manager' })
  const fold = (label: string, body: string): string => `<details class="v2-whm-data__fold"><summary>${esc(label)}</summary>${body}</details>`
  return page(input, '/whm/services/web', t(msgctxt('theme:v2', 'Web server')), t(msgctxt('theme:v2', 'One reviewed web stack, per-account process identity and tested configuration changes.')),
    kpis + split(section('web-settings', t(msgctxt('theme:v2', 'Engine and workers')), form, { 'data-whm-detail-section': 'web-stack' }), section('web-backend', t(msgctxt('theme:v2', 'Backend connection')), `<dl class="v2-whm-data__facts"><div><dt>${esc(t(msgctxt('theme:v2', 'Saved HTTP port')))}</dt><dd>${saved ? technical(saved.backendPort) : '—'}</dd></div><div><dt>${esc(t(msgctxt('theme:v2', 'Saved TLS port')))}</dt><dd>${saved ? technical(saved.backendTlsPort) : '—'}</dd></div></dl>` + readback) + fold(t(msgctxt('theme:v2', 'Request flow')), architecture) + fold(t(msgctxt('theme:v2', 'Proxy configuration reference')), proxy) + fold(t(msgctxt('theme:v2', 'Test gate')), gate))
    + section('web-pending', t(msgctxt('theme:v2', 'Pending change')), table(t, t(msgctxt('theme:v2', 'Pending configuration difference')), [msgctxt('theme:v2', 'Setting'), msgctxt('theme:v2', 'Current'), msgctxt('theme:v2', 'Proposed'), msgid('State')], {}, t(msgctxt('theme:v2', 'No reviewed configuration difference has been read.'))) + actions(button(t(msgctxt('theme:v2', 'Discard pending change')), { 'data-server-settings-discard': true }, !canManage || !saved)) + note(t(msgctxt('theme:v2', 'The server reads the complete current document, preserves unrelated settings, checks syntax and reports the actual reconcile result.'))), { 'data-whm-detail-section': 'web-pending' })
    + fold(t(msgid('Global configuration and includes')), section('web-directives', t(msgid('Global configuration and includes')), directives, { 'data-whm-detail-section': 'web-directives' }))
    + fold(t(msgctxt('theme:v2', 'Changes from defaults')), comparison)
    + fold(t(msgctxt('theme:v2', 'Generations')), section('web-generations', t(msgctxt('theme:v2', 'Generations')), generations + field('whm-web-restore-generation', t(msgctxt('theme:v2', 'Generation to restore')), { kind: 'select', name: 'web-restore-generation', dir: 'ltr', disabled: true, hooks: { 'data-whm-web-generation': true }, options: [{ value: '', label: t(msgid('Pending')) }] }) + actions(button(t(msgctxt('theme:v2', 'Restore selected generation')), { 'data-whm-web-rollback': true })) + status(t(msgctxt('theme:v2', 'Guarded generation restore needs qualified server admission. Reading history does not qualify restoration.')), { 'data-whm-web-rollback-admission': true }), { 'data-whm-detail-section': 'web-generations' }))
    + fold(t(msgid('Web Stack Builder')), webStackBuilder)
    + fold(t(msgid('OpenLiteSpeed Manager')), openLiteSpeedManager), undefined, `<a class="v2-btn" href="#v2-whm-data-web-pending">${esc(t(msgctxt('theme:v2', 'Review pending change')))}</a>`)
}


/** Only the Web Server document loads this supplemental presentation. */
export const WHM_WEB_SERVER_CSS = `
.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-whm-data__split{align-items:stretch}
.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-whm-data__split>*{display:flex;flex-direction:column;gap:var(--space-3);min-inline-size:0}
.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-whm-data__split>*>:last-child{flex:1}
.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-whm-web__flow{list-style:none;padding:0;display:grid;grid-template-columns:repeat(3,minmax(0,1fr));gap:var(--space-2)}
.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-whm-web__hop{display:flex;flex-direction:column;gap:var(--space-2);padding:var(--space-2);min-inline-size:0;border:1px solid var(--line);border-radius:var(--radius-notice);background:var(--subtle)}
.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-whm-web__hop :is(h3,p){margin:0;overflow-wrap:anywhere}
.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-whm-web__hop h3{font-size:14px;line-height:1.45;font-weight:600}
.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-whm-web__via{display:flex;align-items:center;justify-content:space-between;gap:var(--space-1);font-size:12px;color:var(--muted)}
.v2-whm-data[data-whm-detail-route="/whm/services/web"][dir="rtl"] .v2-whm-web__arrow{transform:scaleX(-1)}
.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-whm-web__state{display:inline-flex;align-items:center;gap:8px;align-self:flex-start;padding:4px 8px;border:1px solid var(--line);border-radius:8px;font-size:12px;color:var(--muted)}
.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-whm-web__code{padding:var(--space-2);border:1px solid var(--line);border-radius:var(--radius-notice);background:var(--code);color:var(--code-text);font-size:12px;line-height:1.7;font-variant-numeric:tabular-nums;inline-size:100%;min-inline-size:0;max-inline-size:100%;box-sizing:border-box;overflow-x:auto;text-align:start;white-space:pre;overflow-wrap:normal}
.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-whm-web__comparison table{min-inline-size:760px}
.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-kpi-row{grid-template-columns:repeat(auto-fit,minmax(min(190px,100%),1fr))}
.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-kpi__value{font-size:20px;overflow-wrap:anywhere;font-variant-numeric:tabular-nums}
.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-whm-web__comparison :is(th,td){overflow-wrap:normal;word-break:normal}
.v2-whm-data[data-whm-detail-route="/whm/services/web"] [data-whm-web-readback] :is(th,td){padding-inline:8px;overflow-wrap:anywhere}
.v2-whm-data[data-whm-detail-route="/whm/services/web"] [data-whm-web-readback] th{overflow-wrap:normal}
.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-whm-web__code code{font-size:inherit}
.v2-whm-data[data-whm-detail-route="/whm/services/web"] [id="v2-whm-data-web-pending"]{scroll-margin-block-start:96px}
.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-whm-web__choice-groups{display:flex;flex-direction:column;gap:var(--space-3);min-inline-size:0}
.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-whm-web__choice-group{display:flex;flex-direction:column;gap:var(--space-1);min-inline-size:0;margin:0;padding:0;border:0}
.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-whm-web__choice-group>legend{margin-block-end:var(--space-1);padding:0;font-size:13px;font-weight:600}
.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-whm-web__choices{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(200px,100%),1fr));gap:var(--space-2)}
.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-whm-web__choice{display:flex;align-items:flex-start;gap:12px;padding:16px;border:1px solid var(--line);border-radius:var(--radius-notice);background:var(--surface);min-inline-size:0;cursor:pointer;transition:background-color 140ms ease-out,border-color 140ms ease-out,color 140ms ease-out,box-shadow 140ms ease-out}
@media(prefers-reduced-motion:reduce){.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-whm-web__choice{transition:none}}
.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-whm-web__choice:hover:not(:has(input:disabled)){border-color:var(--line-strong);background:var(--subtle)}
.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-whm-web__choice>input{flex:none;margin:3px 0 0}
.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-whm-web__choice:has(input:checked){border-color:var(--accent);background:var(--accent-soft)}
.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-whm-web__choice:has(input:disabled){cursor:not-allowed}
.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-whm-web__choice:has(input:disabled:not(:checked)){background:var(--sunken);color:var(--text-2)}
.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-whm-web__choice:has(input:focus-visible){outline:2px solid var(--accent);outline-offset:2px}
.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-whm-web__choice-text{display:flex;flex-direction:column;gap:8px;min-inline-size:0}
.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-whm-web__choice-head{display:flex;flex-wrap:wrap;align-items:center;gap:8px}
.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-whm-web__choice .v2-muted{font-size:12px;line-height:1.5}
@media(max-width:900px){.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-whm-web__flow{grid-template-columns:minmax(0,1fr)}}
@media(max-width:600px){.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-kpi-row{grid-template-columns:repeat(2,minmax(0,1fr))}.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-kpi{min-inline-size:0}.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-kpi__value{font-size:18px;overflow-wrap:anywhere}.v2-whm-data[data-whm-detail-route="/whm/services/web"] .v2-whm-web__code{white-space:pre-wrap;overflow-wrap:break-word}}
`
