import { actions, button, context, esc, field, fields, link, note, page, section, status, table, type WhmDataPageInput } from './common.ts'
import { renderV2CtrEngine, renderV2CtrList } from './ctr-sections.ts'

function engineFacts(t: ReturnType<typeof context>['t']): string {
  return `<dl class="v2-whm-data__facts">${['podman', 'docker'].map(engine => `<div><dt>${engine === 'podman' ? 'Podman' : 'Docker'}</dt><dd data-sw-engine-state="${engine}">—</dd></div>`).join('')}<div><dt>${esc(t(msgid('Observed at')))}</dt><dd data-sw-observed>—</dd></div></dl>`
}
export function renderV2WhmContainers(input: WhmDataPageInput, engine = false): string {
  const { t, canRead, canManage } = context(input)
  const title = t(engine ? msgctxt('theme:v2', 'Container engine') : msgid('Containers'))
  const route = engine ? '/whm/software/containers/engine' : '/whm/software/containers'
  const read = actions(button(t(engine ? msgctxt('theme:v2', 'Read engine') : msgctxt('theme:v2', 'Read containers')), { 'data-sw-refresh': true }, !canRead) + link(t(engine ? msgid('Containers') : msgctxt('theme:v2', 'Engine settings')), engine ? '/whm/software/containers' : '/whm/software/containers/engine') + (engine ? '' : link(t(msgctxt('theme:v2', 'Install an engine')), '/whm/software/catalog')))
  let body: string
  if (engine) {
    const list = (key: string, title: string, headers: readonly string[]) => section(`container-engine-${key}`, title, table(t, title, headers, { [`data-sw-${key}`]: true }))
    body = section('container-engine-daemon', t(msgctxt('theme:v2', 'Engine settings')), engineFacts(t) + read + status(t(msgid('Pending')), { 'data-sw-status': true }) + table(t, t(msgctxt('theme:v2', 'Engine facts')), [msgctxt('theme:v2', 'Engine'), msgctxt('theme:v2', 'OCI runtime'), msgctxt('theme:v2', 'Storage driver'), msgctxt('theme:v2', 'Cgroup version'), msgctxt('theme:v2', 'Rootless')], { 'data-sw-facts': true }) + note(t(msgid('These tables show host engines. Docker stays as the operator installed it; changes below apply to rootless stores.'))))
      + list('images', t(msgctxt('theme:v2', 'Images')), [msgctxt('theme:v2', 'Image digest'), msgctxt('theme:v2', 'Tags'), msgid('Size'), msgctxt('theme:v2', 'Engine')])
      + list('registries', t(msgctxt('theme:v2', 'Registries')), [msgctxt('theme:v2', 'Registry'), msgctxt('theme:v2', 'Engine')])
      + list('networks', t(msgctxt('theme:v2', 'Networks')), [msgctxt('theme:v2', 'Network'), msgctxt('theme:v2', 'Driver'), msgctxt('theme:v2', 'Network identifier'), msgctxt('theme:v2', 'Engine')])
      + list('volumes', t(msgctxt('theme:v2', 'Volumes')), [msgctxt('theme:v2', 'Volume'), msgctxt('theme:v2', 'Driver'), msgctxt('theme:v2', 'Engine')])
      + renderV2CtrEngine(input)
  } else {
    body = section('containers-engines', t(msgctxt('theme:v2', 'Container engines')), note(t(msgctxt('theme:v2', 'Podman and Docker are read using their documented formats. Reading creates or executes nothing.'))) + engineFacts(t) + read + status(t(msgid('Pending')), { 'data-sw-status': true }) + note(t(msgctxt('theme:v2', 'Account rootless containers are managed in each account and are not listed as host containers.'))))
      + section('containers-list', t(msgid('Containers')), fields(field('v2-sw-containers-engine', t(msgctxt('theme:v2', 'Engine')), { kind: 'select', disabled: true, hooks: { 'data-sw-filter-engine': true }, options: [{ value: '', label: t(msgctxt('theme:v2', 'All engines')) }, { value: 'podman', label: 'Podman' }, { value: 'docker', label: 'Docker' }] }) + field('v2-sw-containers-search', t(msgctxt('theme:v2', 'Search containers')), { kind: 'input', type: 'search', dir: 'ltr', disabled: true, hooks: { 'data-sw-filter-search': true } })) + table(t, t(msgid('Containers')), [msgctxt('theme:v2', 'Container'), msgctxt('theme:v2', 'Engine'), msgctxt('theme:v2', 'Image'), msgid('State'), msgid('Status'), msgctxt('theme:v2', 'Ports'), msgid('Actions')], { 'data-sw-containers': true }, t(msgid('Pending'))) + note(t(msgctxt('theme:v2', 'A stop sends SIGTERM before engine termination. Host job completion requires the observed new state.'))) + `<p data-sw-job hidden>${link(t(msgctxt('theme:v2', 'Open host jobs')), '/whm/jobs', { 'data-sw-job-link': true })}</p>`)
      + renderV2CtrList(input)
  }
  return page(input, route, title, t(msgctxt('theme:v2', 'Observed host containers and engine resources.')), body, { [engine ? 'data-sw-container-engine' : 'data-sw-containers']: true, 'data-sw-can-read': String(canRead), ...(engine ? {} : { 'data-sw-can-manage': String(canManage) }) })
}

export function renderV2WhmAddonServices(input: WhmDataPageInput): string {
  const { t, canRead, canManage } = context(input)
  return page(input, '/whm/software/addon-services', t(msgctxt('theme:v2', 'Add-on services')), t(msgctxt('theme:v2', 'Memory caches, message brokers and search services.')), section('addon-services', t(msgctxt('theme:v2', 'Add-on services')), note(t(msgctxt('theme:v2', 'Unit state comes from systemd. Package changes use the software center preview.'))) + actions(button(t(msgctxt('theme:v2', 'Read services')), { 'data-sw-addons-refresh': true }, !canRead) + link(t(msgctxt('theme:v2', 'Install service')), '/whm/software/catalog')) + status(t(msgid('Pending')), { 'data-sw-addons-status': true }) + table(t, t(msgctxt('theme:v2', 'Add-on services')), [msgid('Service'), msgid('Type'), msgid('Package'), msgid('Unit'), msgid('State'), msgctxt('theme:v2', 'Start at boot'), msgid('Actions')], { 'data-sw-addons-rows': true }, t(msgid('Pending'))) + note(t(msgctxt('theme:v2', 'Search services installed by an administrator may be controlled only through the existing reviewed service job.'))) + `<p data-sw-addons-job hidden>${link(t(msgctxt('theme:v2', 'Open host jobs')), '/whm/jobs', { 'data-sw-addons-job-link': true })}</p>`)
    + section('addon-configuration', t(msgctxt('theme:v2', 'Service configuration')), `<div class="v2-whm-data__stack" data-wc-addon-config>${note(t(msgctxt('theme:v2', 'Review and apply bounded systemd drop-in memory limits and bind addresses for listed add-on services.')))}`
      + fields(field('v2-wc-addon-service', t(msgid('Service')), { kind: 'select', disabled: !canRead, hooks: { 'data-wc-addon-service': true }, options: [{ value: 'memcached', label: 'Memcached' }, { value: 'rabbitmq', label: 'RabbitMQ' }, { value: 'elasticsearch', label: 'Elasticsearch' }, { value: 'opensearch', label: 'OpenSearch' }] })
        + field('v2-wc-addon-memory', t(msgid('Memory limit (MiB)')), { kind: 'input', type: 'number', dir: 'ltr', disabled: !canManage, value: '256', min: 64, max: 65536, hooks: { 'data-wc-addon-memory': true } })
        + field('v2-wc-addon-bind', t(msgid('Bind address')), { kind: 'select', disabled: !canManage, hooks: { 'data-wc-addon-bind': true }, options: [{ value: '127.0.0.1', label: '127.0.0.1' }, { value: '::1', label: '::1' }, { value: '0.0.0.0', label: '0.0.0.0' }] })
        + field('v2-wc-addon-maxconn', t(msgid('Max connections (optional)')), { kind: 'input', type: 'number', dir: 'ltr', disabled: !canManage, min: 16, max: 65535, hooks: { 'data-wc-addon-maxconn': true } }))
      + actions(button(t(msgctxt('theme:v2', 'Read config')), { 'data-wc-addon-config-read': true }, !canRead) + button(t(msgctxt('theme:v2', 'Preview drop-in')), { 'data-wc-addon-config-preview': true }, !canManage) + button(t(msgctxt('theme:v2', 'Apply drop-in')), { 'data-wc-addon-config-apply': true }, !canManage))
      + status(t(msgctxt('theme:v2', 'Load or preview an add-on drop-in configuration.')), { 'data-wc-addon-config-status': true })
      + `<pre class="v2-mono" dir="ltr" role="region" tabindex="0" aria-label="${esc(t(msgctxt('theme:v2', 'Drop-in configuration preview')))}" data-wc-addon-config-output>—</pre></div>`), { 'data-sw-addons': true, 'data-sw-can-read': String(canRead), 'data-sw-can-manage': String(canManage) })
}
