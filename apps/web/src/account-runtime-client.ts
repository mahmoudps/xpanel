/// <reference lib="dom" />
import type { MessageValues } from './i18n.ts'
import './i18n.ts'
import { DISPLAY_DATETIME_BINDING, formatDisplayDateTime as sharedFormatDisplayDateTime } from './tokens.ts'
import { readAccountRuntimeView } from '../../../packages/os/src/account-runtime-command.ts'
import type { AccountRuntimeClientView } from '../../../packages/os/src/account-runtime-command.ts'
import { clientTemplateSlot as canonicalClientTemplateSlot, cloneClientTemplate as canonicalCloneClientTemplate } from './client-templates.ts'
import { frameAccess as canonicalFrameAccess, withFrameRequest } from './read-only-frame.ts'
import { ASCII_BYTES_BINDING, formatIsolatedBytes as canonicalFormatClientBytes } from './display-format.ts'
// Module-local alias: the binding source defines it again from ASCII_BYTES_BINDING.
const formatClientBytes = canonicalFormatClientBytes
export { readAccountRuntimeView }
const frameAccess = canonicalFrameAccess
const formatDisplayDateTime = sharedFormatDisplayDateTime
const clientTemplateSlot = canonicalClientTemplateSlot
const cloneClientTemplate = canonicalCloneClientTemplate

function runtimeClientTemplates(root: HTMLElement, kind: string) {
  const locate = (name: string, tag: string, slots: readonly string[]) => {
    const matches = [...root.querySelectorAll<HTMLTemplateElement>(`template[data-xp-template="${name}"]`)]
      .filter(template => template.closest('[data-runtime-workspace]') === root)
    if (matches.length !== 1 || !matches[0]?.content) throw new Error('runtime_client_template_unavailable')
    const template = matches[0]
    cloneClientTemplate(template, tag, slots)
    return () => cloneClientTemplate(template, tag, slots)
  }
  const slots = kind === 'apps' ? ['name', 'runtime', 'address', 'state', 'health', 'actions']
    : kind === 'containers' ? ['name', 'image', 'state', 'since', 'ports', 'actions'] : ['name', 'state', 'version', 'socket', 'memory', 'actions']
  return { stack: kind === 'containers' ? locate('runtime-stack-row', 'tr', ['name', 'services', 'ports', 'actions']) : null, row: locate(`runtime-${kind}-row`, 'tr', slots), empty: locate('runtime-empty-row', 'tr', ['message']),
    actions: locate('runtime-actions', 'div', []), action: locate('runtime-action', 'button', ['label']), chip: locate('runtime-chip', 'span', ['label']),
    env: locate('runtime-env-row', 'tr', ['name', 'value', 'remove']), envEmpty: locate('runtime-env-empty', 'tr', ['message']) }
}

type Ask = (options: Record<string, unknown>) => Promise<unknown>
/** Apps, containers and caches of the signed-in account; every change is revision-checked and read back from the server. */
function bindAccountRuntime(askDialog: Ask | undefined, parse: typeof readAccountRuntimeView): void {
  const t = (message: string, values?: MessageValues): string => xpT(message, values)
  document.querySelectorAll<HTMLElement>('[data-runtime-workspace]').forEach(root => {
    if (root.dataset.runtimeBound === 'true') return
    root.dataset.runtimeBound = 'true'
    const kind = root.dataset.runtimeWorkspace
    const q = <T extends HTMLElement>(selector: string): T | null => root.querySelector<T>(selector)
    const status = q<HTMLElement>('[data-runtime-status]'), refresh = q<HTMLButtonElement>('[data-runtime-refresh]'), log = q<HTMLElement>('[data-runtime-log]')
    if (!status || !refresh || !log || !['apps', 'containers', 'cache'].includes(kind ?? '')) return
    let templates: ReturnType<typeof runtimeClientTemplates>
    try { templates = runtimeClientTemplates(root, kind!) } catch {
      root.querySelectorAll<HTMLInputElement | HTMLSelectElement | HTMLButtonElement>('input,select,button').forEach(control => { control.disabled = true })
      status.dataset.state = 'unavailable'; status.textContent = t('These services are unavailable here. Nothing was read or changed.'); return
    }
    const field = <T extends HTMLInputElement | HTMLSelectElement>(key: string): T => root.querySelector<T>('[data-runtime-input="' + key + '"]')!
    const action = (key: string): HTMLButtonElement | null => q<HTMLButtonElement>('[data-runtime-action="' + key + '"]')
    // Reads run in a read-only frame too; changes need the manage flag outside one.
    const access = frameAccess(root, 'data-runtime-can-read', 'data-runtime-can-manage'), transport = access.request, readable = access.readable, admitted = access.writable
    let view: AccountRuntimeClientView | null = null, busy = false, editing: string | null = null
    const note = (state: string, message: string): void => { status.dataset.state = state; status.textContent = message; status.setAttribute('role', state === 'failed' || state === 'uncertain' ? 'alert' : 'status') }
    const make = (tag: string, text = '', attrs: Record<string, string> = {}): HTMLElement => { const node = document.createElement(tag); node.textContent = text; for (const [k, v] of Object.entries(attrs)) node.setAttribute(k, v); return node }
    const stateLabel = (state: string): string => state === 'running' ? t('Running') : state === 'starting' ? t('Starting') : state === 'stopped' ? t('Stopped') : state === 'failed' ? t('Failed') : t('Unknown')
    const chip = (text: string, tone: string): HTMLElement => { const node = templates.chip(); clientTemplateSlot(node, 'label').textContent = text; node.dataset.stateChip = tone; return node }
    const stateChip = (state: string): HTMLElement => chip(stateLabel(state), state === 'running' ? 'ok' : state === 'failed' ? 'problem' : 'unavailable')
    const megabytes = (bytes: number | null): string => bytes === null ? t('Unavailable') : formatClientBytes(bytes)
    const row = (cells: Record<string, string | HTMLElement>): HTMLElement => { const tr = templates.row(); for (const [name, value] of Object.entries(cells)) clientTemplateSlot(tr, name).replaceChildren(value); return tr }
    const empty = (body: HTMLElement, text: string, environment = false): void => { const tr = environment ? templates.envEmpty() : templates.empty(); clientTemplateSlot(tr, 'message').textContent = text; body.replaceChildren(tr) }
    const rowButton = (label: string, op: string, name: string, enabled: boolean): HTMLButtonElement => { const b = templates.action() as HTMLButtonElement; clientTemplateSlot(b, 'label').textContent = label; b.dataset.runtimeRow = op; b.dataset.runtimeName = name; b.dataset.runtimeBlocked = String(!enabled); b.disabled = true; return b }
    const actions = (...buttons: HTMLButtonElement[]): HTMLElement => { const wrap = templates.actions(); wrap.append(...buttons); return wrap }
    const envBody = q<HTMLElement>('[data-runtime-env]')
    const envRow = (name = '', value = ''): void => {
      if (!envBody) return
      if (!envBody.querySelector('input')) envBody.replaceChildren()
      const tr = templates.env(), n = clientTemplateSlot(tr, 'name', 'input') as HTMLInputElement, v = clientTemplateSlot(tr, 'value', 'input') as HTMLInputElement
      n.setAttribute('aria-label', t('Name')); v.setAttribute('aria-label', t('Value'))
      n.value = name; v.value = value
      const remove = clientTemplateSlot(tr, 'remove', 'button') as HTMLButtonElement; remove.textContent = t('Remove')
      remove.addEventListener('click', () => { if (busy || !admitted()) return; tr.remove(); if (!envBody.querySelector('input')) empty(envBody, t('No variables.'), true) })
      envBody.append(tr)
    }
    const envValue = (): Record<string, string> => { const out: Record<string, string> = {}; for (const tr of envBody?.querySelectorAll<HTMLElement>('tr') ?? []) { if (!tr.querySelector('input')) continue; const n = clientTemplateSlot(tr, 'name', 'input') as HTMLInputElement, v = clientTemplateSlot(tr, 'value', 'input') as HTMLInputElement; if (n.value.trim()) out[n.value.trim()] = v.value } return out }
    const fillEnv = (entries: { name: string; value: string }[]): void => { if (!envBody) return; empty(envBody, t('No variables.'), true); for (const e of entries) envRow(e.name, e.value) }
    const failure = (error: unknown): void => {
      const detail = error && typeof error === 'object' ? (error as Record<string, any>).details ?? (error as Record<string, any>).detail : null
      const code = error && typeof error === 'object' ? Number((error as Record<string, any>).status) : NaN
      if (detail && detail.stateChanged === false) note('failed', code === 409 ? t('The configuration changed. Read again before changing it.') : code === 412 ? t('This is unavailable on this server right now. Nothing was changed.') : code === 403 ? t('Your plan does not allow this. Nothing was changed.')
        : code === 422 ? t('A plan limit was reached. Nothing was changed.') : code === 500 ? t('The change did not pass the server configuration tests and was undone.') : code === 404 ? t('It no longer exists. Read again.') : t('The change was refused. Nothing was changed.'))
      else note('uncertain', t('The outcome is unknown. Read again before retrying.'))
    }
    const webStatus = (status: string): string => status === 'staging' ? t('Staging') : status === 'staged' ? t('Staged') : status === 'deploying' ? t('Deploying') : status === 'running' ? t('Running') : status === 'stopped' ? t('Stopped') : t('Failed')
    const webFailure = (failure: string | null): string => failure === 'stage' ? t('Staging failed. Read the staging log.') : failure === 'build' ? t('The build failed. Read the deployment log.') : failure === 'start' ? t('The application did not start. Read the application log.') : ''
    const webChip = (w: NonNullable<AccountRuntimeClientView['apps'][number]['webapp']>): HTMLElement => { const node = chip(webStatus(w.status), w.status === 'running' ? 'ok' : w.status === 'errored' ? 'problem' : 'unavailable'); if (w.failure) node.title = webFailure(w.failure); return node }
    const webActions = (a: AccountRuntimeClientView['apps'][number]): HTMLButtonElement[] => {
      const w = a.webapp!, working = w.status === 'staging' || w.status === 'deploying'
      return [rowButton(t('Edit'), 'edit', a.name, !working), rowButton(w.deployedAt ? t('Redeploy') : t('Deploy'), w.deployedAt ? 'webapp.redeploy' : 'webapp.deploy', a.name, !working && (w.failure !== 'stage') && w.status !== 'staging'),
        rowButton(a.enabled ? t('Stop') : t('Start'), a.enabled ? 'app.stop' : 'app.start', a.name, !working && !!w.deployedAt), rowButton(t('Restart'), 'app.restart', a.name, a.enabled && !working),
        rowButton(w.mode === 'production' ? t('Development mode') : t('Production mode'), 'webapp.mode', a.name, w.category === 'server' && !working), rowButton(t('Log'), w.failure === 'stage' || !w.deployedAt ? 'log:stage' : 'log:deploy', a.name, true), rowButton(t('Remove'), 'app.remove', a.name, !working)]
    }
    let watching: ReturnType<typeof setTimeout> | null = null
    const paintApps = (v: AccountRuntimeClientView): void => {
      for (const r of v.host.runtimes) { const node = q<HTMLElement>('[data-runtime-version="' + r.kind + '"]'); if (node) node.textContent = r.available ? t('Version {version}', { version: r.version ?? '' }) : r.reason === 'bundler-missing' ? t('Bundler is not installed') : r.reason === 'proxy-unavailable' ? t('Unavailable: systemd socket proxy missing') : r.reason === 'venv-missing' ? t('Unavailable: python3-venv is not installed') : t('Not installed') }
      const body = q<HTMLElement>('[data-runtime-apps]')!, domains = new Map(v.domains.map(d => [d.id, d.name]))
      if (!v.apps.length) empty(body, v.plan.apps ? t('No application yet.') : t('Your plan does not include applications.'))
      else body.replaceChildren(...v.apps.map(a => row({ name: a.name, runtime: a.runtime === 'node' ? 'Node.js' : a.runtime === 'python' ? 'Python' : 'Ruby', address: (domains.get(a.domainId) ?? t('Domain removed')) + (a.path === '/' ? '' : a.path),
        state: a.webapp ? webChip(a.webapp) : a.preflight?.length && !a.enabled ? chip(t('Needs setup'), 'problem') : stateChip(a.state),
        health: a.health === null ? t('Not checked') : chip(String(a.health), a.health < 500 ? 'ok' : 'problem'),
        actions: a.webapp ? actions(...webActions(a)) : actions(rowButton(t('Edit'), 'edit', a.name, true), rowButton(a.enabled ? t('Stop') : t('Start'), a.enabled ? 'app.stop' : 'app.start', a.name, a.enabled || !a.preflight?.length), rowButton(t('Restart'), 'app.restart', a.name, a.enabled), rowButton(t('Remove'), 'app.remove', a.name, true)) })))
      for (const key of ['domain', 'web-domain']) {
        const domain = field<HTMLSelectElement>(key) as HTMLSelectElement | null, keep = domain?.value
        domain?.replaceChildren(...v.domains.map(d => { const o = make('option', d.name) as HTMLOptionElement; o.value = d.id; return o }))
        if (domain && v.domains.some(d => d.id === keep)) domain.value = keep!
      }
      if (watching) clearTimeout(watching)
      watching = v.apps.some(a => a.webapp?.status === 'staging' || a.webapp?.status === 'deploying') ? setTimeout(() => { if (root.isConnected && !busy) void load() }, 5000) : null
      const current = v.apps.find(a => a.name === editing)
      const deps = q<HTMLElement>('[data-runtime-deps]')
      const ready = q<HTMLElement>('[data-runtime-preflight]')
      if (ready) {
        const fix = (p: string): string => p === 'root-missing' ? t('The application root does not exist. Upload the code first, for example with Git & deployments.') : p === 'startup-missing' ? t('The startup file is not in the application root.')
          : p === 'node-modules-missing' ? t('package.json lists packages that are not installed. Run Install dependencies.') : p === 'venv-missing' ? t('The Python environment .venv is missing. Run Install dependencies.')
          : p === 'gemfile-missing' ? t('Ruby apps need a Gemfile in the application root, with gem "puma".') : p === 'puma-missing' ? t('puma is not in the Gemfile. Add gem "puma", then run Install dependencies.') : t('The gems are not installed. Run Install dependencies.')
        ready.replaceChildren(!current ? make('p', t('Save the application first')) : current.preflight === null ? make('p', t('Readiness could not be checked on this server.')) : !current.preflight.length ? make('p', t('Ready to start: every file the runtime needs is in place.'))
          : (() => { const list = make('ul'); list.append(...current.preflight!.map(p => make('li', fix(p)))); return list })())
      }
      if (deps) deps.textContent = !current ? t('Save the application first') : current.deps === 'none' ? t('Never run') : current.deps === 'running' ? t('Running') : current.deps === 'succeeded' ? t('Succeeded') : t('Failed')
    }
    const paintContainers = (v: AccountRuntimeClientView): void => {
      const stat = (key: string, text: string): void => { const node = q<HTMLElement>('[data-runtime-stat="' + key + '"]'); if (node) node.textContent = text }
      const h = v.host.containers
      stat('engine', h.available ? t('Podman {version}, rootless', { version: h.version ?? '' }) : h.reason === 'no-subordinate-ids' ? t('Unavailable: no subordinate IDs for this account') : h.reason === 'newuidmap-missing' ? t('Unavailable: newuidmap is not installed') : t('Podman is not installed'))
      stat('count', t('{used} of {max}', { used: v.containers.length, max: v.plan.maxContainers }))
      stat('cleanup', v.imageCleanup === 'none' ? t('Never run') : v.imageCleanup === 'running' ? t('Running') : v.imageCleanup === 'succeeded' ? t('Succeeded') : t('Failed'))
      stat('memory', megabytes(v.containers.reduce<number | null>((sum, c) => c.memoryBytes === null ? sum : (sum ?? 0) + c.memoryBytes, null)))
      stat('limits', t('Memory {memory} · CPU {cpu} · Processes {processes}', { memory: v.plan.memoryMb === null ? t('Unlimited') : formatClientBytes(v.plan.memoryMb * 1048576), cpu: v.plan.cpuPercent === null ? t('Unlimited') : v.plan.cpuPercent + '%', processes: v.plan.maxProcesses ?? t('Unlimited') }))
      const body = q<HTMLElement>('[data-runtime-containers]')!
      if (!v.containers.length) empty(body, v.plan.containers ? t('No container yet.') : t('Your plan does not include containers.'))
      else body.replaceChildren(...v.containers.map(c => row({ name: c.name, image: c.image, state: stateChip(c.state), since: c.since ? formatDisplayDateTime(c.since) : '—', ports: t('None published'),
        actions: actions(rowButton(c.enabled ? t('Stop') : t('Start'), c.enabled ? 'container.stop' : 'container.start', c.name, true), rowButton(t('Restart'), 'container.restart', c.name, c.enabled), rowButton(t('Log'), 'log:ctr', c.name, true), rowButton(t('Remove'), 'container.remove', c.name, true)) })))
    }
    const paintStacks = (v: AccountRuntimeClientView): void => {
      const body = q<HTMLElement>('[data-runtime-stacks]')
      if (!body) return
      if (!v.stacks.length) { empty(body, t('No stacks run under this account.')); return }
      body.replaceChildren(...v.stacks.map(stack => {
        const tr = templates.stack!()
        clientTemplateSlot(tr, 'name').textContent = stack.name
        clientTemplateSlot(tr, 'services').textContent = stack.enabled ? stack.services.map(service => service.name + ': ' + stateLabel(service.state)).join(', ') : t('Stopped by your administrator')
        clientTemplateSlot(tr, 'ports').textContent = stack.services.flatMap(service => service.ports).join(', ') || t('None published')
        clientTemplateSlot(tr, 'actions').replaceChildren(actions(...stack.services.map(service => rowButton(service.name, 'log:ctr', stack.name + '-' + service.name, true))))
        return tr
      }))
    }
    const paintCache = (v: AccountRuntimeClientView): void => {
      const stat = (key: string, text: string): void => { const node = q<HTMLElement>('[data-runtime-stat="' + key + '"]'); if (node) node.textContent = text }
      for (const c of v.cache) stat(c.service, c.enabled ? stateLabel(c.state) : t('Disabled'))
      stat('memory', megabytes(v.cache.reduce<number | null>((sum, c) => c.memoryBytes === null ? sum : (sum ?? 0) + c.memoryBytes, null)))
      stat('cap', formatClientBytes(v.plan.cacheMaxMb * 1048576))
      const body = q<HTMLElement>('[data-runtime-cache]')!
      body.replaceChildren(...v.cache.map(c => {
        const host = v.host.cache.find(h => h.service === c.service)!
        return row({ name: c.service === 'redis' ? 'Redis' : 'Memcached', state: host.available || c.enabled ? stateChip(c.enabled ? c.state : 'stopped') : chip(t('Not installed'), 'unavailable'), version: host.version ?? t('Unavailable'), socket: c.socket,
          memory: c.memoryMb === null ? t('Not set') : formatClientBytes(c.memoryMb * 1048576),
          actions: actions(rowButton(c.enabled ? t('Disable') : t('Enable'), c.enabled ? 'cache.disable' : 'cache.enable', c.service, v.plan.cache && (c.enabled || host.available)), rowButton(t('Log'), 'log:cache', c.service, true)) })
      }))
      const chosen = v.cache.find(c => c.service === field<HTMLSelectElement>('service').value) ?? v.cache[0]!
      field<HTMLInputElement>('socket').value = chosen.socket
      field<HTMLInputElement>('memory').max = String(v.plan.cacheMaxMb)
      if (!field<HTMLInputElement>('memory').value) field<HTMLInputElement>('memory').value = String(chosen.memoryMb ?? Math.min(64, v.plan.cacheMaxMb))
    }
    const lock = (): void => {
      const on = admitted() && !busy && view !== null
      refresh.disabled = busy || !admitted()
      for (const node of root.querySelectorAll<HTMLInputElement | HTMLSelectElement>('[data-runtime-input]')) if (!(node instanceof HTMLInputElement && node.readOnly)) node.disabled = !on
      const can = (key: string, allowed: boolean): void => { const b = action(key); if (b) b.disabled = !on || !allowed }
      const app = view?.apps.find(a => a.name === editing)
      can('app-new', !!view?.plan.apps && view.apps.length < view.plan.maxApps); can('app-save', !!view?.plan.apps && !!view?.domains.length); can('env-add', true)
      can('web-stage', !!view?.plan.apps && !!view?.domains.length && view.apps.length < view.plan.maxApps)
      can('app-deps', !!app && !app.webapp); can('app-log', !!app); can('deps-log', !!app); can('ctr-run', !!view?.plan.containers && !!view?.host.containers.available && view.containers.length < view.plan.maxContainers); can('ctr-prune', !!view?.host.containers.available && view?.imageCleanup !== 'running')
      const cache = view?.cache.find(c => c.service === (root.querySelector<HTMLSelectElement>('[data-runtime-input="service"]')?.value ?? ''))
      can('cache-save', !!view?.plan.cache); can('cache-flush', !!cache?.enabled)
      if (kind === 'apps' && editing !== null) field<HTMLInputElement>('name').disabled = true
      for (const b of root.querySelectorAll<HTMLButtonElement>('[data-runtime-row]')) b.disabled = !on || b.dataset.runtimeBlocked === 'true'
      for (const control of envBody?.querySelectorAll<HTMLInputElement | HTMLButtonElement>('input,button') ?? []) control.disabled = !on
    }
    const load = async (message?: string): Promise<void> => {
      if (busy || !readable()) return
      busy = true; lock(); if (!message) note('reading', t('Reading…'))
      try {
        const next = parse(await transport!('GET', '/api/account/runtime'))
        if (!readable()) return
        view = next
        if (kind === 'apps') paintApps(next); else if (kind === 'containers') { paintContainers(next); paintStacks(next) } else paintCache(next)
        note('read', message ?? t('Read from the server.'))
      } catch { if (readable()) note('failed', t('The services could not be read. Read again; nothing was changed.')) }
      finally { busy = false; lock() }
    }
    const send = async (body: Record<string, unknown>, done: string, confirm?: { title: string; body: string }): Promise<void> => {
      if (busy || !admitted() || !view) return
      if (confirm) {
        let approved = false
        try { approved = typeof askDialog === 'function' && await askDialog({ title: confirm.title, body: confirm.body, danger: true, confirm: t('Confirm') }) === true } catch { approved = false }
        if (!approved) return
      }
      busy = true; lock(); note('reading', t('Applying the change…'))
      let ok = false
      try { await transport!('POST', '/api/account/runtime', { ...body, expectedRevision: view.revision }); ok = true } catch (error) { failure(error) }
      finally { busy = false }
      if (ok) await load(done); else lock()
    }
    const readLog = async (target: string): Promise<void> => {
      if (busy || !readable()) return
      busy = true; lock(); log.textContent = t('Reading…')
      try {
        const reply = await transport!('GET', '/api/account/runtime/log?target=' + encodeURIComponent(target)) as { lines?: unknown }
        const lines = Array.isArray(reply?.lines) ? reply.lines.filter((line): line is string => typeof line === 'string') : null
        log.textContent = lines === null ? t('The log could not be read.') : lines.length ? lines.join('\n') : t('The log is empty.')
      } catch { log.textContent = t('The log could not be read.') }
      finally { busy = false; lock() }
    }
    root.addEventListener('click', event => {
      const target = (event.target as HTMLElement).closest<HTMLButtonElement>('[data-runtime-row]')
      if (!target || target.disabled || !view) return
      const op = target.dataset.runtimeRow!, name = target.dataset.runtimeName!
      if (op === 'edit') {
        const a = view.apps.find(x => x.name === name)
        if (!a) return
        editing = a.name
        field<HTMLSelectElement>('runtime').value = a.runtime; field<HTMLInputElement>('name').value = a.name; field<HTMLInputElement>('root').value = a.root; field<HTMLInputElement>('startup').value = a.startup
        field<HTMLSelectElement>('domain').value = a.domainId; field<HTMLInputElement>('path').value = a.path; fillEnv(a.env)
        paintWebSettings(a)
        const setup = q<HTMLElement>('[data-runtime-setup]'); if (setup) { setup.hidden = false; paintApps(view) }
        lock(); return
      }
      if (op === 'log:ctr') { void readLog('ctr:' + name); return }
      if (op === 'log:stage' || op === 'log:deploy') { void readLog(op.slice(4) + ':' + name); return }
      if (op === 'webapp.mode') { const w = view.apps.find(x => x.name === name)?.webapp; if (w) void send({ op, name, mode: w.mode === 'production' ? 'development' : 'production' }, t('The run mode changed.')); return }
      if (op === 'webapp.deploy' || op === 'webapp.redeploy') { void send({ op, name }, t('The deployment started. Its state below updates by itself.')); return }
      if (op === 'log:cache') { void readLog('cache:' + name); return }
      if (op === 'cache.enable' || op === 'cache.disable') {
        const c = view.cache.find(x => x.service === name)!
        void send({ op: 'cache.save', service: name, enabled: op === 'cache.enable', memoryMb: c.memoryMb ?? Math.min(64, view.plan.cacheMaxMb) }, op === 'cache.enable' ? t('The cache is enabled.') : t('The cache is disabled.'))
        return
      }
      const removing = op.endsWith('.remove'), stopping = op.endsWith('.stop')
      void send({ op, name }, removing ? t('Removed.') : stopping ? t('Stopped.') : t('Done. The state below is read from the server.'), removing ? { title: t('Remove {name}?', { name }), body: t('Its service stops and its saved settings are deleted. Files in your home directory stay.') } : stopping ? { title: t('Stop {name}?', { name }), body: t('It stays stopped until you start it again.') } : undefined)
    })
    const tabs = [...root.querySelectorAll<HTMLButtonElement>('[data-runtime-tab]')]
      .filter(tab => tab.closest('[data-runtime-workspace]') === root)
    const panels = [...root.querySelectorAll<HTMLElement>('[data-runtime-panel]')]
      .filter(panel => panel.closest('[data-runtime-workspace]') === root)
    const usableTabs = (): HTMLButtonElement[] => tabs.filter(tab => !tab.disabled && !tab.hidden
      && tab.getAttribute('aria-disabled') !== 'true' && !tab.closest('fieldset:disabled')
      && panels.filter(panel => panel.dataset.runtimePanel === tab.dataset.runtimeTab).length === 1)
    const selectTab = (selected: HTMLButtonElement, focus = false): void => {
      if (!usableTabs().includes(selected)) return
      for (const tab of tabs) { tab.setAttribute('aria-selected', String(tab === selected)); tab.tabIndex = tab === selected ? 0 : -1 }
      for (const panel of panels) panel.hidden = panel.dataset.runtimePanel !== selected.dataset.runtimeTab
      if (focus) selected.focus()
    }
    const initialTab = usableTabs().find(tab => tab.getAttribute('aria-selected') === 'true') ?? usableTabs()[0]
    if (initialTab) selectTab(initialTab)
    for (const tab of tabs) {
      tab.addEventListener('click', () => selectTab(tab))
      tab.addEventListener('keydown', event => {
        if (event.altKey || event.ctrlKey || event.metaKey) return
        const available = usableTabs(), index = available.indexOf(tab)
        if (index < 0) return
        const direction = getComputedStyle(tab).direction
        const rtl = direction === 'rtl' || direction !== 'ltr' && tab.closest('[dir]')?.getAttribute('dir') === 'rtl'
        const step = event.key === 'ArrowRight' ? rtl ? -1 : 1 : event.key === 'ArrowLeft' ? rtl ? 1 : -1 : 0
        const next = event.key === 'Home' ? available[0] : event.key === 'End' ? available.at(-1)
          : step ? available[(index + step + available.length) % available.length] : undefined
        if (!next) return
        event.preventDefault(); selectTab(next, true)
      })
    }
    action('env-add')?.addEventListener('click', () => envRow())
    const webBox = q<HTMLElement>('[data-runtime-webapp]')
    const paintWebSettings = (a: AccountRuntimeClientView['apps'][number] | null): void => {
      if (!webBox) return
      webBox.hidden = !a?.webapp
      if (!a?.webapp) return
      const w = a.webapp, d = w.deployedAt ? null : w.detected
      field<HTMLSelectElement>('web-category').value = d?.category ?? w.category
      field<HTMLInputElement>('web-framework').value = d?.framework ?? w.framework
      field<HTMLInputElement>('web-build').value = (d ? d.buildCommand : w.buildCommand) ?? ''
      field<HTMLInputElement>('web-start').value = (d ? d.startCommand : w.startCommand) ?? ''
      field<HTMLInputElement>('web-output').value = (d ? d.outputDir : w.outputDir) ?? ''
      if (d) { field<HTMLSelectElement>('runtime').value = d.runtime; field<HTMLInputElement>('startup').value = d.startup }
      const note = q<HTMLElement>('[data-runtime-detected]')
      if (note) note.textContent = !d ? t('Detection runs on a staged application that has not been deployed.') : d.confidence === 'high' ? t('Detected {framework}. The settings below are suggestions.', { framework: d.framework }) : d.confidence === 'medium' ? t('Probably {framework}. Check the settings below.', { framework: d.framework }) : t('Could not identify the framework with confidence. Check the settings below.')
    }
    action('web-stage')?.addEventListener('click', () => {
      const kind = field<HTMLSelectElement>('web-kind').value, source = kind === 'git' ? { kind, url: field<HTMLInputElement>('web-url').value.trim(), branch: field<HTMLInputElement>('web-branch').value.trim() || null } : { kind, path: field<HTMLInputElement>('web-url').value.trim().replace(/^\/+/, '') }
      const app = { name: field<HTMLInputElement>('web-name').value.trim(), source, subfolder: field<HTMLInputElement>('web-subfolder').value.trim().replace(/^\/+|\/+$/g, '') || null, domainId: field<HTMLSelectElement>('web-domain').value, path: field<HTMLInputElement>('web-path').value.trim() || '/' }
      if (!/^[a-z0-9](?:[a-z0-9-]{0,30}[a-z0-9])?$/.test(app.name) || !field<HTMLInputElement>('web-url').value.trim() || !app.domainId) { note('failed', t('Enter a name, a source and a domain. Nothing was staged.')); return }
      void send({ op: 'webapp.stage', app }, t('Staging started. Nothing is served until you deploy it.'))
    })
    action('app-new')?.addEventListener('click', () => {
      editing = null
      paintWebSettings(null)
      for (const key of ['name', 'root', 'startup']) field<HTMLInputElement>(key).value = ''
      field<HTMLInputElement>('path').value = '/'; fillEnv([])
      const setup = q<HTMLElement>('[data-runtime-setup]'); if (setup) setup.hidden = false
      if (view) paintApps(view); lock(); field<HTMLInputElement>('name').focus()
    })
    action('app-save')?.addEventListener('click', () => {
      const app = { name: field<HTMLInputElement>('name').value.trim(), runtime: field<HTMLSelectElement>('runtime').value, root: field<HTMLInputElement>('root').value.trim().replace(/^\/+|\/+$/g, ''), startup: field<HTMLInputElement>('startup').value.trim(), domainId: field<HTMLSelectElement>('domain').value, path: field<HTMLInputElement>('path').value.trim().replace(/(.)\/+$/, '$1') || '/', env: envValue() }
      if (!/^[a-z0-9](?:[a-z0-9-]{0,30}[a-z0-9])?$/.test(app.name) || !app.root || !app.startup || !app.domainId) { note('failed', t('Enter a name, an application root, a startup file and a domain. Nothing was saved.')); return }
      if (view?.apps.find(a => a.name === editing)?.webapp) {
        const text = (key: string): string | null => field<HTMLInputElement>(key).value.trim() || null
        void send({ op: 'webapp.configure', name: app.name, config: { domainId: app.domainId, path: app.path, runtime: app.runtime, category: field<HTMLSelectElement>('web-category').value, framework: field<HTMLInputElement>('web-framework').value.trim() || 'unknown', startup: app.startup, startCommand: text('web-start'), buildCommand: text('web-build'), outputDir: text('web-output'), env: app.env } }, t('Saved. Deploy the application to apply the new settings.'))
        return
      }
      const saved = editing === null ? t('Saved stopped. Install its dependencies, then start it.') : t('Saved. A running application was restarted with the new settings.')
      void send({ op: 'app.save', app }, saved).then(() => { if (view?.apps.some(a => a.name === app.name)) { editing = app.name; paintApps(view); lock() } })
    })
    action('app-deps')?.addEventListener('click', () => { if (editing) void send({ op: 'app.deps', name: editing }, t('The dependency install started. Read the install log for its progress.')) })
    action('app-log')?.addEventListener('click', () => { if (editing) void readLog('app:' + editing) })
    action('deps-log')?.addEventListener('click', () => { if (editing) void readLog('deps:' + editing) })
    action('ctr-run')?.addEventListener('click', () => {
      const container = { name: field<HTMLInputElement>('name').value.trim(), image: field<HTMLInputElement>('image').value.trim(), env: envValue() }
      if (!/^[a-z0-9](?:[a-z0-9-]{0,30}[a-z0-9])?$/.test(container.name) || !container.image) { note('failed', t('Enter a container name and an image. Nothing was started.')); return }
      void send({ op: 'container.run', container }, t('The container is starting; the image is pulled first. Read its log for progress.'))
    })
    action('ctr-prune')?.addEventListener('click', () => { void send({ op: 'container.prune' }, t('Image cleanup started. Read again to see when it is done.'), { title: t('Reclaim image space?'), body: t('Every image no running container uses is removed. A stopped container pulls its image again when it starts.') }) })
    root.querySelector<HTMLSelectElement>('[data-runtime-input="service"]')?.addEventListener('change', () => { if (!view) return; const c = view.cache.find(x => x.service === field<HTMLSelectElement>('service').value)!; field<HTMLInputElement>('socket').value = c.socket; field<HTMLInputElement>('memory').value = String(c.memoryMb ?? Math.min(64, view.plan.cacheMaxMb)); lock() })
    action('cache-save')?.addEventListener('click', () => {
      if (!view) return
      const service = field<HTMLSelectElement>('service').value, memoryMb = Number(field<HTMLInputElement>('memory').value), c = view.cache.find(x => x.service === service)!
      if (!Number.isInteger(memoryMb) || memoryMb < 8 || memoryMb > view.plan.cacheMaxMb) { note('failed', t('Choose a memory limit from 8 to {max} MiB. Nothing was saved.', { max: view.plan.cacheMaxMb })); return }
      void send({ op: 'cache.save', service, enabled: c.enabled, memoryMb }, t('Settings saved.'))
    })
    action('cache-flush')?.addEventListener('click', () => { const service = field<HTMLSelectElement>('service').value; void send({ op: 'cache.flush', service }, t('The cache was flushed.'), { title: t('Flush {name}?', { name: service === 'redis' ? 'Redis' : 'Memcached' }), body: t('Every cached value is removed.') }) })
    if (!readable()) { refresh.disabled = true; note('unavailable', t('These services are unavailable here. Nothing was read or changed.')); return }
    refresh.addEventListener('click', () => { void load() })
    void load()
  })
}
export const ACCOUNT_RUNTIME_CLIENT_BINDING = withFrameRequest(`(()=>{const formatClientBytes=${ASCII_BYTES_BINDING};${clientTemplateSlot.toString()};${cloneClientTemplate.toString()};${runtimeClientTemplates.toString()};const formatDisplayDateTime=${DISPLAY_DATETIME_BINDING};const parse=${readAccountRuntimeView.toString()};const bind=${bindAccountRuntime.toString()};return (ask)=>bind(ask,parse);})()`)
