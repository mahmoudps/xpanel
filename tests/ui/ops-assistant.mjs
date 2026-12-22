// Use the existing SPA build. Pass --preview for an interactive, offline simulation.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { injectTestScript } from '../browser/csp-violations.mjs'
import fixture from './fixtures/ops-assistant.json' with { type: 'json' }
import { headerAlertReplies } from './fixtures/header-alerts.mjs'

const root = resolve(import.meta.dirname, '../..')
const dist = resolve(root, 'apps/ui/dist')
const origin = 'https://xwhm.invalid:2087'
const routePath = '/whm/monitoring/health/ops-assistant'
const firewallPath = '/whm/security/firewall'
const floodPath = '/whm/security/flood'
const floodApi = '/api/server/sec/flood'
const api = '/api/server/ops-assistant'
const preview = process.argv.includes('--preview')
const axe = readFileSync(new URL(import.meta.resolve('axe-core/axe.min.js')), 'utf8')
process.env.PLAYWRIGHT_BROWSERS_PATH ??= resolve(root, '.tools/playwright-browsers')
const { chromium, expect } = await import('@playwright/test')
delete process.env.XPANEL_OPS_DEFAULT_MODE

async function openDemo(browser, {
  language = 'en', theme = 'light', kind = 'root', enabled = true, longTarget = false, noGrants = false, firewall, hermes,
}) {
  const context = await browser.newContext({
    offline: true, serviceWorkers: 'block', colorScheme: theme, viewport: { width: 1280, height: 900 },
  })
  const auth = { surface: 'xwhm', entryPoint: 'xwhm', mfaMode: 'disabled' }
  const responses = {
    ...headerAlertReplies,
    '/api/auth/context': {
      ...auth, defaultLocale: language, externalProviders: [], offlineMode: false,
      branding: { productName: 'xWHM', defaultTheme: theme, defaultDensity: 'comfortable' },
    },
    '/api/auth/me': {
      ...auth, principal: { kind, id: kind, username: kind, login: kind }, opsAssistant: enabled,
      home: '/whm', csrfToken: null, adminPreferences: { language, theme, density: 'comfortable' },
    },
    '/api/auth/ui-preferences': {
      state: 'default', uiTheme: 'tools-grid', stylesheet: null, revision: 'offline',
      choices: [{ id: 'tools-grid' }, { id: 'standard' }],
    },
    [api]: preview ? fixture : { ...fixture, explanation: '<em data-demo>Plain text</em>' },
  }
  const unexpected = []
  const latest = fixture.history.find(e => e.action === 'hermes-review')
  if (hermes === 'suggestion') {
    const target = latest.advice.action
    const policies = [
      ...Array.from({ length: 94 }, (_, i) => ({
        action: 'enable:sample-' + i + '.service', granted: true, module: 'infrastructure',
        revision: 0, mode: 'automatic', trigger: 'request',
      })),
      ...[latest.action, target].map(id => fixture.policies.find(p => p.action === id)),
    ]
    responses[api] = {
      ...fixture, simulation: false, policies, actions: policies.map(p => p.action),
      pending: fixture.pending.filter(r => r.action === target), history: [latest], hermes: { state: 'ready' },
    }
  } else if (hermes) {
    responses[api].hermes = { state: hermes === 'unavailable' ? 'unavailable' : 'ready', sources: 2,
      engine: hermes === 'unavailable' ? null : { provider: 'deepseek', model: 'DeepSeek V4.1 Flash' } }
    const unsafe = { ...latest, advice: {
      text: '<img src="https://model.invalid" data-model> **approve** \u202e', action: '[link](https://model.invalid)', decision: 'queued',
      engine: 'deepseek', problem: null,
    } }
    responses[api].history = hermes === 'hostile' ? [unsafe]
      : hermes === 'no-result' ? [] : [{ ...latest, id: 'later', status: 'unavailable', advice: hermes === 'declined'
        ? { text: '', action: null, decision: 'none', engine: 'deepseek', problem: 'declined' } : null }, latest]
  }
  if (firewall) {
    const pending = { id: 'example-change', kind: firewall.kind, canConfirm: firewall.canConfirm,
      deadline: new Date((fixture.summary.measuredAt + 120) * 1000).toISOString() }
    const shared = { revision: 'offline', pending, confirmWindowSeconds: 120 }
    responses['/api/firewall'] = {
      ...shared, rules: [], prefixLists: [], enabled: true, blockPing: false, session: { ip: null },
    }
    const effective = {
      enabled: true, adaptive: false, pingPerSecond: 25, connectionsPerAddress: null,
      newConnectionsPerSecond: 60, newConnectionsBurst: 120, udpPacketsPerSecond: null,
      webConnectionsPerAddress: null, webRequestsPerSecond: null, webRequestBurst: null,
    }
    responses[floodApi] = { ...shared, state: 'saved', policy: { ...effective, networkReviewed: true }, effective }
    responses['/api/firewall/bans'] = { state: 'read', bans: [] }
  }
  if (noGrants) {
    responses[api] = {
      ...fixture, simulation: false, actions: [], pending: [], history: [], overall: 'critical',
      summary: { ...fixture.summary, diskPercent: 98 },
      policies: fixture.policies.map(p => ({ ...p, mode: 'denied', granted: false })),
    }
  }
  if (longTarget) {
    const action = 'restart:' + 's'.repeat(120) + '.service'
    responses[api] = {
      ...fixture, simulation: false, actions: [action], history: [
        { id: 'check-network', action: 'flood-protect', status: 'verify', at: fixture.summary.measuredAt,
          metrics: { confirmWindowSeconds: 120 }, mode: 'approval', revision: 1, rollback: null },
        { id: 'reversal', action: 'archive-logs', status: 'completed', at: fixture.summary.measuredAt,
          metrics: {}, mode: 'approval', revision: 2, rollbackOf: 'example-archives', rollback: null },
        fixture.history.find(entry => entry.id === 'example-archives'),
      ],
      policies: [{ action, module: 'infrastructure', granted: true, mode: 'approval', revision: 0, trigger: 'condition' }],
      pending: [{ action, preview: 'example-request', canApprove: true, expiresAt: fixture.summary.measuredAt + 60, impact: null }],
    }
  }
  responses[api] = { ...responses[api], profile: 'custom' }
  let confirmClick = false
  let reads = 0
  await context.routeWebSocket('**/*', () => {}) // A local peer with no upstream.
  await context.route('**/*', route => {
    const request = route.request()
    const url = new URL(request.url())
    const path = url.pathname
    if (url.origin === origin && request.method() === 'GET') {
      if (path === routePath || path === firewallPath || path === floodPath) return route.fulfill({ path: resolve(dist, 'index.html') })
      if (/^\/(assets|fonts\/plex)\/[\w.-]+\.(js|css|woff2|svg|png)$/.test(path)) {
        return route.fulfill({ path: resolve(dist, path.slice(1)) })
      }
      if (path === api) reads++
      if (Object.hasOwn(responses, path)) return route.fulfill({ json: responses[path] })
    }
    if (confirmClick && url.origin === origin && request.method() === 'POST' && path === '/api/firewall/confirm') {
      confirmClick = false
      assert.deepEqual(request.postDataJSON(), { id: 'example-change' })
      responses['/api/firewall'].pending = null
      responses[floodApi].pending = null
      return route.fulfill({ json: { confirmed: true, pending: null } })
    }
    unexpected.push(request.method() + ' ' + path)
    return route.abort()
  })
  const page = await context.newPage()
  page.on('pageerror', error => unexpected.push(error.message))
  if (longTarget || firewall || hermes === 'suggestion') await page.clock.install({ time: new Date(fixture.summary.measuredAt * 1000) })
  await page.goto(origin + (firewall?.path ?? routePath))
  const main = page.getByRole('main')
  const addon = main.getByRole('region', { name: 'Hermes Agent' })
  if (firewall) {
    const ar = language === 'ar'
    const confirm = main.getByRole('button', { name: ar ? 'تأكيد استمرار الاتصال' : 'Confirm connectivity' })
    await expect(main.getByText(/Automatic rollback|تعود الإعدادات السابقة تلقائيًا|تُستعاد الإعدادات السابقة تلقائيًا/)).toBeVisible()
    if (firewall.kind === 'flood' && firewall.path === firewallPath) {
      await expect(main.getByRole('link', { name: 'Review flood limits' })).toHaveAttribute('href', floodPath)
    } else if (!firewall.canConfirm) {
      await expect(main.getByText('يمكن تأكيد التغيير من جلسة xWHM التي طبّقته فقط.')).toBeVisible()
      await injectTestScript(page, axe)
      await auditSizes(page, language, theme, 'Firewall')
    } else if (firewall.kind === 'rules') {
      await expect(confirm).toBeEnabled()
      await injectTestScript(page, axe)
      await auditSizes(page, language, theme, 'Firewall')
      await page.clock.fastForward(121_000)
      await expect(main.getByText('The confirmation window has closed. Check the current settings.')).toBeVisible()
    } else {
      await expect(confirm).toBeEnabled()
      confirmClick = true
      await confirm.click()
      await expect(main.getByText(/Automatic rollback/)).toHaveCount(0)
      assert.equal(confirmClick, false)
    }
    await expect(confirm).toHaveCount(0)
  } else if (!enabled || kind !== 'root') {
    await expect(main.getByText('404', { exact: true })).toBeVisible()
    assert.equal(reads, 0)
    await expect(main.getByText('xPanel Ops Assistant')).toHaveCount(0)
  } else if (noGrants) {
    await expect(main.getByText('Critical', { exact: true })).toBeVisible()
    await expect(addon.getByText('Disabled', { exact: true })).toBeVisible()
    await expect(addon).toContainText('work without Hermes')
    await main.getByRole('tab', { name: 'Modules and policies' }).click()
    await expect(main.getByText('No operations granted on this server.')).toBeVisible()
    await expect(autonomy(main)).toBeDisabled()
    await expect(main.getByRole('button', { name: 'Evaluate rules' })).toBeDisabled()
    await openIndividualPolicies(main)
    await expect(main.locator('tbody button')).toHaveCount(0)
  } else if (longTarget) {
    await expect(addon.getByText('Unknown', { exact: true })).toBeVisible()
    await page.setViewportSize({ width: 320, height: 900 })
    await main.getByRole('tab', { name: 'Approvals' }).click()
    await main.getByRole('button', { name: 'Approve and run' }).click()
    const dialog = page.getByRole('dialog')
    await expect(dialog.getByRole('textbox')).toHaveCount(0)
    await page.evaluate(async () => { await document.fonts.ready })
    assert.ok(await dialog.evaluate(el => el.scrollWidth <= el.clientWidth))
    await page.keyboard.press('Escape')
    await expect(dialog).toHaveCount(0)
    await main.getByRole('button', { name: 'Approve and run' }).click()
    await expect(dialog.getByRole('button', { name: 'Approve and run' })).toBeEnabled()
    await page.clock.fastForward(61_000)
    await expect(dialog).toHaveCount(0)
    await expect(main.getByText('Expired', { exact: true })).toBeVisible()
    await main.getByRole('tab', { name: 'History' }).click()
    await expect(main.getByText(/within 120 seconds.*same xWHM session/)).toBeVisible()
    await expect(main.getByRole('link', { name: 'Review in Flood Protection' })).toHaveAttribute('href', floodPath)
    await main.getByRole('button', { name: 'Acknowledge outcome' }).click()
    await expect(dialog).toContainText('Acknowledge only after confirmation or expiry.')
    await page.keyboard.press('Escape')
    await expect(dialog).toHaveCount(0)
    await expect(main.getByText(/Reverses the change at/)).toBeVisible()
    await expect(main).not.toContainText('example-archives')
  } else if (hermes === 'suggestion') {
    await checkSuggestion(page, responses[api], language)
  } else if (hermes) {
    await expect(main.getByText('Root disk', { exact: true })).toBeVisible()
    await expect(main).toContainText(responses[api].explanation)
    await expect(addon).toContainText(hermes === 'unavailable' ? 'No AI provider' : 'AI provider connected')
    await expect(addon.getByRole('button', { name: 'Connect a provider' })).toHaveCount(hermes === 'unavailable' ? 1 : 0)
    await expect(addon).toContainText('Recent data sources')
    if (hermes === 'no-result') await expect(addon.getByRole('button', { name: 'Review now' })).toBeDisabled()
    if (hermes === 'unavailable') await expect(addon.getByRole('button', { name: 'Review now' })).toHaveCount(0)
    if (hermes === 'hostile') {
      await expect(addon).toContainText('DeepSeek V4.1 Flash')
      await expect(addon).toContainText('Provider DeepSeek')
      for (const tab of ['Summary', 'History']) {
        await main.getByRole('tab', { name: tab }).click()
        await expect(main.getByText('Recommendation unavailable.')).toBeVisible()
        await expect(main.getByText('Sent for approval')).toBeVisible()
        await expect(main.locator('[data-model], a[href*="model.invalid"]')).toHaveCount(0)
        await expect(main).not.toContainText(/model\.invalid|\u202e|\*\*approve\*\*/)
      }
    } else if (hermes === 'declined') {
      await expect(addon).toContainText('Check the key and the balance.')
      await main.getByRole('tab', { name: 'History' }).click()
      await expect(main).toContainText('Check the key and the balance.')
    } else {
      await expect(addon).toContainText(hermes === 'no-result' ? 'No review recorded yet.' : 'Unavailable')
      await expect(addon).toContainText('work without Hermes')
      await expect(addon).not.toContainText(latest.advice.text)
    }
  } else {
    await expect(main.locator('h1')).toHaveText('xPanel Ops Assistant')
    await expect(main.getByText(language === 'ar' ? /محاكاة/ : /simulation/i).first()).toBeVisible()
    await expect(main).toContainText(responses[api].explanation)
    await expect(main.locator('[data-demo]')).toHaveCount(0)
    assert.ok(reads > 0)
    await expect(addon).toContainText(latest.advice.text)
    if (preview) await page.waitForEvent('close', { timeout: 0 })
    else {
      await checkLayout(page, language, theme)
      if (language === 'en' && theme === 'light') {
        for (const [label, tab, action] of [
          ['Hermes policy', 'Modules and policies', 'hermes-review'],
          ['Review action policy', 'Modules and policies', latest.advice.action],
          ['View approvals', 'Approvals', latest.advice.action],
        ]) {
          await main.getByRole('tab', { name: 'Summary' }).click()
          await addon.getByRole('button', { name: label }).click()
          await expect(main.getByRole('tab', { name: tab })).toBeFocused()
          await expect(main.getByText(action, { exact: true }).first()).toBeVisible()
          await expect(main.getByText('rebuild-index', { exact: true })).toHaveCount(tab === 'Approvals' ? 1 : 0)
        }
      }
    }
  }
  if (!preview) assert.deepEqual(unexpected, [])
  await context.close()
}

function autonomy(main, ar = false) {
  return main.getByRole('combobox', { name: ar ? 'مستوى التحكم' : 'Autonomy', exact: true })
}

async function openIndividualPolicies(main, ar = false) {
  const toggle = main.getByRole('button', { name: ar ? 'سياسات الإجراءات' : 'Individual policies', exact: true })
  await expect(toggle).toBeVisible()
  if (await toggle.getAttribute('aria-expanded') === 'false') await toggle.click()
  await expect(toggle).toHaveAttribute('aria-expanded', 'true')
}

// Simulate a policy change in another session while an approval is already open.
async function checkSuggestion(page, report, language) {
  const ar = language === 'ar'
  const main = page.getByRole('main')
  const addon = main.getByRole('region', { name: 'Hermes Agent' })
  const tab = name => main.getByRole('tab', { name }).click()
  const dialog = page.getByRole('dialog')
  const latest = report.history[0]
  const action = latest.advice.action
  const mode = ar ? 'اقتراح فقط' : 'Suggest only'
  const decision = ar ? 'لم يُنفّذ الإجراء' : 'No approval requested or action run'
  const change = id => {
    report.actions = report.actions.filter(a => a !== id)
    report.policies = report.policies.map(p => p.action !== id ? p : { ...p, mode: 'suggestion', revision: p.revision + 1 })
    report.pending = report.pending.filter(r => r.action !== id)
  }
  await page.setViewportSize({ width: 320, height: 900 })
  await tab(ar ? 'الموافقات' : 'Approvals')
  const approve = ar ? 'موافقة وتنفيذ' : 'Approve and run'
  await main.getByRole('button', { name: approve }).click()
  await expect(dialog.getByRole('button', { name: approve })).toBeEnabled()
  change(action)
  report.history = [{ ...latest, advice: { ...latest.advice, decision: 'suggested' } }]
  await page.clock.fastForward(16_000)
  await expect(dialog).toHaveCount(0)
  await expect(main).toContainText(ar ? 'لا توجد طلبات بانتظار الموافقة' : 'No pending approvals')
  await tab(ar ? 'السجل' : 'History')
  await expect(main).toContainText(decision)
  await tab(ar ? 'الملخص' : 'Summary')
  await expect(addon).toContainText(decision)
  await expect(addon).toContainText(latest.advice.text)
  await expect(addon.getByRole('button', { name: ar ? 'عرض الموافقات' : 'View approvals' })).toHaveCount(0)
  await tab(ar ? 'الوحدات والسياسات' : 'Modules and policies')
  const profile = autonomy(main, ar)
  await expect(profile).toHaveText(ar ? 'إعدادات مختلطة' : 'Mixed')
  await expect(main.locator('tbody tr').first()).not.toBeVisible()
  await profile.press('Enter')
  await expect(page.getByRole('option')).toHaveCount(4)
  await page.getByRole('option', { name: ar ? 'القيادة الذاتية الكاملة' : 'Full autonomy', exact: true }).click()
  const submit = dialog.getByRole('button', { name: ar ? 'تطبيق على الكل' : 'Apply to all', exact: true })
  await expect(submit).toBeEnabled()
  await page.keyboard.press('Escape')
  await expect(dialog).toHaveCount(0)
  await expect(profile).toHaveText(ar ? 'إعدادات مختلطة' : 'Mixed')
  await openIndividualPolicies(main, ar)
  await expect(main.locator('tbody tr')).toHaveCount(25)
  await main.getByRole('searchbox').fill(action)
  const select = main.getByRole('combobox', { name: new RegExp(action) })
  await expect(select).toHaveText(mode)
  await expect(main.locator('tbody').getByRole('button')).toHaveCount(0)
  await expect(main.getByRole('button', { name: ar ? 'تقييم القواعد' : 'Evaluate rules' })).toBeDisabled()
  assert.ok(await select.locator('span').first().evaluate(el => el.scrollWidth <= el.clientWidth))
  await select.press('Enter')
  await expect(page.getByRole('option')).toHaveCount(4)
  await expect(page.getByRole('option', { name: mode })).toBeFocused()
  await page.keyboard.press('Escape')
  await expect(select).toBeFocused()
  change(latest.action)
  report.hermes = { state: 'disabled' }
  // The refreshed scope contains just two scheduled checks, both suggestion-only.
  report.policies = report.policies.filter(p => p.trigger === 'scheduled')
  report.actions = []
  await page.clock.fastForward(31_000)
  await tab(ar ? 'الملخص' : 'Summary')
  await expect(addon).toContainText(ar ? 'لن يقرأ Hermes القياسات' : 'Hermes will not read measurements')
  await expect(addon).not.toContainText(latest.advice.text)
  await expect(addon.getByRole('button')).toHaveCount(1)
  await addon.getByRole('button', { name: ar ? 'سياسة Hermes' : 'Hermes policy' }).click()
  await expect(main.getByRole('combobox', { name: /hermes-review/ })).toHaveText(mode)
  await expect(main.locator('tbody').getByRole('button')).toHaveCount(0)
  await expect(main).toContainText(ar ? 'تقتصر الصلاحيات على الفحوص المجدولة' : 'Only scheduled checks are granted')
  await profile.click()
  await expect(page.getByRole('option', { name: ar ? 'طلب موافقتي' : 'Require my approval' })).toBeDisabled()
  await expect(page.getByRole('option', { name: ar ? 'الاقتراح فقط' : 'Suggest only' })).toBeDisabled()
  await expect(page.getByRole('option', { name: ar ? 'القيادة الذاتية الكاملة' : 'Full autonomy' })).toBeEnabled()
  await expect(page.getByRole('option', { name: ar ? 'منع التنفيذ' : 'Deny' })).toBeEnabled()
  await page.keyboard.press('Escape')
}

async function checkLayout(page, language, theme) {
  const html = page.locator('html')
  await expect(html).toHaveAttribute('lang', language)
  await expect(html).toHaveAttribute('dir', language === 'ar' ? 'rtl' : 'ltr')
  await expect(html).toHaveAttribute('data-theme', theme)
  await injectTestScript(page, axe)
  const main = page.getByRole('main')
  const names = language === 'ar'
    ? ['الملخص', 'الوحدات والسياسات', 'الموافقات', 'السجل']
    : ['Summary', 'Modules and policies', 'Approvals', 'History']
  await expect(main.getByRole('tab')).toHaveCount(names.length)
  for (const [index, name] of names.entries()) {
    const tab = main.getByRole('tab', { name })
    await tab.click()
    await expect(tab).toHaveAttribute('aria-selected', 'true')
    if (index === 1) {
      const ar = language === 'ar'
      await expect(autonomy(main, ar)).toBeDisabled()
      await expect(main.locator('tbody tr').first()).not.toBeVisible()
      await auditSizes(page, language, theme, name)
      await openIndividualPolicies(main, ar)
      await expect(main.locator('tbody tr')).toHaveCount(fixture.policies.length)
      await expect(main.getByRole('combobox', { name: /rebuild-index/ })).toBeDisabled()
      const run = main.getByRole('button', { name: language === 'ar' ? 'تشغيل الآن' : 'Run now' })
      await expect(run).not.toHaveCount(0)
      for (const each of await run.all()) await expect(each).toBeDisabled()
    } else if (index === 2) {
      await expect(main.getByRole('button', { name: language === 'ar' ? 'موافقة وتنفيذ' : 'Approve and run' })).toBeDisabled()
      await expect(main.getByText(language === 'ar' ? 'للعرض فقط' : 'View only')).toBeVisible()
    } else if (index === 3) {
      await expect(main).toContainText(language === 'ar' ? 'توصية النموذج' : 'Model recommendation')
      await expect(main).toContainText(language === 'ar' ? 'الضغط على الذاكرة' : 'Memory pressure')
      await expect(main).toContainText('8520 MiB')
      const logReview = main.locator('tbody tr').filter({ hasText: 'analyze-logs' })
      const ar = language === 'ar'
      await expect(logReview).toContainText(ar ? 'يحتاج إلى مراجعة' : 'Needs review')
      await expect(logReview).toContainText(ar ? 'تغطية جزئية' : 'Partial coverage')
      await expect(logReview).toContainText(ar ? 'غير متاح' : 'Unavailable')
      await expect(logReview).toContainText(ar ? 'ارتفاع ملحوظ' : 'Sharp increase')
      await expect(logReview).toContainText(ar ? 'الأخطاء في الساعة الأسبق 2' : 'Errors in prior hour 2')
      await expect(logReview).toContainText(ar ? 'راجع الأحداث الحرجة' : 'Check critical events')
      await expect(logReview).not.toContainText(/previousJournalErrors|loginCoverage|auditAlert/)
      await expect(logReview.locator('bdi[dir="ltr"]').filter({ hasText: /^6$/ })).toBeVisible()
      await expect(main.getByRole('button', { name: language === 'ar' ? 'استعادة السياسة' : 'Restore policy' })).toBeDisabled()
      await expect(main.getByRole('button', { name: language === 'ar' ? 'تراجع' : 'Roll back', exact: true })).toBeDisabled()
      await expect(main.getByRole('button', { name: language === 'ar' ? 'الإقرار بمراجعة النتيجة' : 'Acknowledge outcome' })).toBeDisabled()
      await expect(main.getByText('xPanel, xWHM, xMail')).toBeVisible()
    }
    await auditSizes(page, language, theme, index === 1 ? name + ' (expanded)' : name)
  }
}

async function auditSizes(page, language, theme, name) {
  for (const width of [320, 390, 1280]) {
    await page.setViewportSize({ width, height: 900 })
    const { overflow, height, searchHeight, tabRows, violations } = await page.evaluate(async () => {
      await document.fonts.ready
      const { violations } = await window.axe.run(document, {
        runOnly: { type: 'tag', values: ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'] },
      })
      return {
        searchHeight: document.querySelector('.tg-header__search').getBoundingClientRect().height,
        tabRows: Array.from(document.querySelectorAll('main [role="tablist"] > [role="tab"]'), el => el.offsetTop),
        overflow: [document.documentElement, ...document.querySelectorAll('main, .ds-table-wrap')]
          .some(el => el.scrollWidth > el.clientWidth),
        height: document.body.scrollHeight,
        violations: violations.map(v => [v.id, v.nodes.map(n => n.target)]),
      }
    })
    const mode = `${language} ${theme} ${name} ${width}px`
    if (name === 'Summary' || name === 'الملخص') {
      const positions = await page.locator('main dl').first().locator('dt').evaluateAll(nodes =>
        nodes.slice(0, 3).map(node => Math.round(node.getBoundingClientRect().top)))
      assert.equal(positions.length, 3, mode)
      assert.equal(positions[0], positions[1], mode)
      if (width <= 390) assert.ok(positions[2] > positions[0], mode)
    }
    if (width <= 390) assert.ok(searchHeight >= 44, mode)
    if (width <= 390 && name !== 'Firewall') {
      // The Arabic web font used to push just the last tab onto a new row after first paint.
      assert.equal(tabRows.length, 4, mode)
      assert.deepEqual(tabRows, [tabRows[0], tabRows[0], tabRows[2], tabRows[2]], mode)
      assert.ok(tabRows[2] >= tabRows[0] + 44, mode)
    }
    assert.equal(overflow, false, mode)
    assert.deepEqual(violations, [], mode)
    console.log(`${mode} passed, body height ${height}px`)
  }
}

// Opt-in local integration uses the disposable Rust fixture, never a supplied host.
async function reviewAndRun(browser) {
  const { createBrowserFixture } = await import('../browser/fixture.mjs')
  process.env.XPANEL_OPS_ASSISTANT = '1'
  process.env.XPANEL_OPS_ACTIONS = 'rebuild-index,audit-changes,archive-logs,mail-retry'
  const panel = await createBrowserFixture({ rootForcePasswordChange: false })
  const page = await browser.newPage()
  let step = 'sign in'
  try {
    page.setDefaultTimeout(15000)
    await page.goto(panel.whmBaseUrl + '/login?lang=en')
    await page.locator('#login-username').fill('root')
    await page.locator('#login-password').fill(panel.rootPassword)
    await page.locator('[data-login-form] button[type="submit"]').click()
    await page.waitForURL('**/whm**')
    step = 'open from Server health'
    await page.goto(panel.whmBaseUrl + '/whm/monitoring/health')
    await page.locator('a[href="' + routePath + '"]').click()
    await expect(page.locator('h1')).toHaveText('xPanel Ops Assistant')
    const main = page.getByRole('main')
    const tab = async name => {
      await main.getByRole('tab', { name }).click()
      if (name === 'Modules and policies') await openIndividualPolicies(main)
    }
    const row = action => main.locator('tbody tr').filter({ hasText: action }).first()
    const button = (parent, name) => parent.getByRole('button', { name, exact: true })
    const dialog = page.getByRole('dialog')
    // The operator's own request never asks for a typed name or a second approval.
    const confirm = async label => {
      await expect(dialog.getByRole('textbox')).toHaveCount(0)
      await button(dialog, label).click()
      await expect(dialog).toHaveCount(0)
    }
    const prepare = async action => {
      await tab('Modules and policies')
      await button(row(action), 'Run now').click()
      await expect(button(dialog, 'Run now')).toBeEnabled()
    }
    const run = async action => {
      await prepare(action)
      await confirm('Run now')
    }
    const leave = async action => {
      await prepare(action)
      await button(dialog, 'Cancel').click()
      await expect(dialog).toHaveCount(0)
    }
    const posts = []
    page.on('request', request => {
      const path = new URL(request.url()).pathname
      if (request.method() === 'POST' && path.startsWith(api + '/')) posts.push(path.slice(api.length + 1))
    })
    step = 'prepare a run and leave it without executing it'
    await leave('rebuild-index')
    assert.deepEqual(posts, ['preview'])
    step = 'reload and reject a saved approval'
    await page.reload()
    await tab('Approvals')
    await button(row('rebuild-index'), 'Reject').click()
    await confirm('Reject')
    await expect(main.getByText('Request rejected.')).toBeVisible()
    assert.deepEqual(posts, ['preview', 'reject'])
    step = 'run an own request with one confirmation'
    await run('rebuild-index')
    await expect(main.getByText('Index rebuilt.')).toBeVisible()
    step = 'set an automatic policy and run on request'
    await tab('Modules and policies')
    await row('rebuild-index').getByRole('combobox').click()
    await page.getByRole('option', { name: 'Automatic' }).click()
    await confirm('Change policy')
    await button(row('rebuild-index'), 'Run now').click()
    await confirm('Run now')
    await expect(main.getByText('Index rebuilt.')).toBeVisible()
    step = 'restore the previous policy with one confirmation'
    await button(main, 'Restore policy').click()
    await confirm('Change policy')
    await tab('Modules and policies')
    await expect(button(row('rebuild-index'), 'Run now')).toBeVisible()
    assert.deepEqual(posts, ['preview', 'reject', 'preview', 'execute', 'policy', 'run', 'policy'])
    step = 'review the inverse of a reversible operation'
    await run('archive-logs')
    await button(row('archive-logs'), 'Roll back').click()
    await expect(dialog).toContainText('existing archives may be deleted on the next rotation')
    await confirm('Roll back')
    await expect(main.getByText('Rolled back', { exact: true }).first()).toBeVisible()
    assert.deepEqual(posts.slice(7), ['preview', 'execute', 'rollback', 'execute'])
    console.log('Rust fixture passed for review, rejection, execution, policy changes and rollback')

    step = 'schedule and pause conditional proposals without executing the action'
    const start = posts.length
    const mail = 'mail-retry'
    const schedule = 'Schedule proposals'
    const pause = 'Pause proposals'
    await tab('Modules and policies')
    await expect(row(mail)).toContainText('Proposals on request')
    for (const label of [schedule, pause, schedule]) {
      await button(row(mail), label).click()
      await confirm(label)
      await expect(button(row(mail), label === schedule ? pause : schedule)).toBeEnabled()
    }
    step = 'restore the manual approval policy from the latest mail policy entry'
    await tab('History')
    await button(row(mail), 'Restore policy').click()
    await confirm(pause)
    await tab('Modules and policies')
    await expect(button(row(mail), schedule)).toBeEnabled()
    await expect(row(mail)).toContainText('Proposals on request')
    await expect(button(row(mail), 'Run now')).toBeEnabled()
    assert.deepEqual(posts.slice(start), ['policy', 'policy', 'policy', 'policy'])
    console.log('Mail proposals scheduled, paused and restored to manual approval with only policy requests')

    step = 'change a pending index request to suggest only and restore the previous policy'
    const beforeSuggestion = posts.length
    await leave('rebuild-index')
    await tab('Modules and policies')
    const select = row('rebuild-index').getByRole('combobox')
    await select.press('Enter')
    await expect(page.getByRole('option', { name: 'Approval', exact: true })).toBeFocused()
    await page.keyboard.press('ArrowUp')
    await expect(page.getByRole('option', { name: 'Suggest only' })).toBeFocused()
    await page.keyboard.press('Enter')
    await expect(dialog).toContainText('It cannot be previewed, queued or run.')
    await confirm('Change policy')
    await expect(select).toHaveText('Suggest only')
    await expect(row('rebuild-index').getByRole('button')).toHaveCount(0)
    await tab('Approvals')
    await expect(main.getByText('No pending approvals')).toBeVisible()
    await tab('History')
    await button(row('rebuild-index'), 'Restore policy').click()
    await confirm('Change policy')
    await tab('Modules and policies')
    await expect(button(row('rebuild-index'), 'Run now')).toBeEnabled()
    assert.deepEqual(posts.slice(beforeSuggestion), ['preview', 'policy', 'policy'])

    step = 'change all granted policies with one confirmed request'
    const beforeProfile = posts.length
    const profile = autonomy(main)
    await expect(profile).toHaveText('Mixed')
    await main.getByRole('searchbox').fill(mail)
    await expect(row(mail)).toBeVisible()
    await expect(row('audit-changes')).toHaveCount(0)
    await button(main, 'Individual policies').click()
    await expect(row(mail)).not.toBeVisible()
    for (const [label, mode, updated] of [['Suggest only', 'Suggest only', 4], ['Require my approval', 'Approval', 3]]) {
      await profile.click()
      await page.getByRole('option', { name: label, exact: true }).click()
      await expect(dialog).toContainText('all granted actions (4)')
      await confirm('Apply to all')
      await expect(profile).toHaveText(label)
      await expect(main.getByText('Policies updated · ' + updated)).toBeVisible()
      await page.reload()
      await tab('Modules and policies')
      await main.getByRole('searchbox').fill('')
      await expect(profile).toHaveText(label)
      await expect(row('audit-changes').getByRole('combobox')).toHaveText('Automatic')
      for (const action of ['rebuild-index', 'archive-logs', mail]) {
        await expect(row(action).getByRole('combobox')).toHaveText(mode)
      }
      if (mode === 'Approval') await expect(button(row(mail), pause)).toBeEnabled()
      else await expect(row(mail).getByRole('button')).toHaveCount(0)
    }
    assert.deepEqual(posts.slice(beforeProfile), ['policy', 'policy'])
    console.log('Confirmed profiles applied to all grants with scheduled checks and conditional proposals verified')
  } catch (cause) {
    throw new Error('Rust fixture failed during ' + step, { cause })
  } finally {
    await page.close()
    await panel.close()
  }
}

// Exercise Stage policy on an ephemeral loopback listener. The .invalid name
// participates in Origin checks only. No request goes to an external server.
// Fixture startup reads process.env when it spawns the API. Start the listeners
// in sequence, with separate databases and ports, then let both timers run.
async function stagePanel({ actions, enabled = true, automatic = false }) {
  const { createBrowserFixture } = await import('../browser/fixture.mjs')
  const { randomBytes } = await import('node:crypto')
  process.env.XPANEL_OPS_ACTIONS = actions
  if (enabled) process.env.XPANEL_OPS_ASSISTANT = '1'
  else delete process.env.XPANEL_OPS_ASSISTANT
  if (automatic) process.env.XPANEL_OPS_DEFAULT_MODE = 'automatic'
  else delete process.env.XPANEL_OPS_DEFAULT_MODE
  return createBrowserFixture({
    stage: true, rootForcePasswordChange: false, credentialNonce: randomBytes(32).toString('hex'),
  })
}

async function stageSession(panel) {
  const { request } = await import('node:http')
  const whm = 'https://whm.stage.invalid:2087'
  const base = new URL(panel.whmApiBaseUrl)
  assert.equal(base.hostname, '127.0.0.1')
  let auth = {}
  function call(path, body, origin = whm) {
    return new Promise((resolve, reject) => {
      const req = request(new URL(path, base), {
        method: body ? 'POST' : 'GET', timeout: 15000,
        headers: { host: new URL(whm).host, origin, 'content-type': 'application/json', ...auth },
      }, async res => {
        try {
          res.setEncoding('utf8')
          let text = ''
          for await (const part of res) text += part
          const data = JSON.parse(text)
          if (path === '/api/auth/login' && res.statusCode === 200) {
            auth = { cookie: res.headers['set-cookie'][0].split(';')[0], 'x-csrf-token': data.csrfToken }
          }
          resolve({ status: res.statusCode, data })
        } catch (error) { reject(error) }
      })
      req.on('timeout', () => req.destroy(new Error('Fixture timeout')))
      req.on('error', reject)
      req.end(body ? JSON.stringify(body) : undefined)
    })
  }
  const login = await call('/api/auth/login', { username: 'root', password: panel.rootPassword })
  assert.equal(login.status, 200)
  return call
}

async function stageAutonomous() {
  const action = 'audit-changes'
  const saved = [['review-security', 'denied'], ['review-accounts', 'suggestion'], ['assess-performance', 'approval']]
  const grants = [action, ...saved.map(([id]) => id)]
  const panel = await stagePanel({ actions: grants.join(','), automatic: true })
  try {
    const call = await stageSession(panel)
    const report = async () => {
      const response = await call(api)
      assert.equal(response.status, 200)
      return response.data
    }
    const before = await report()
    assert.equal(before.profile, 'automatic')
    const rule = (data, id) => data.policies.find(p => p.action === id)
    const history = (data, id) => data.history.filter(e => e.action === id)
      .map(e => [e.status, e.mode, e.revision])
    const initialPolicy = ['policy', 'automatic', 1]
    for (const id of grants) {
      const initial = rule(before, id)
      assert.equal(initial.granted, true)
      assert.equal(initial.trigger, 'scheduled')
      assert.equal(initial.mode, 'automatic')
      assert.equal(initial.revision, 1)
      assert.deepEqual(history(before, id), [initialPolicy])
    }
    // Keep the installed audit policy. The first tick must respect every operator override.
    for (const [id, mode] of saved) {
      const change = await call(api + '/policy', { action: id, mode, revision: 1, confirm: id })
      assert.equal(change.status, 200)
      assert.equal(change.data.revision, 2)
    }
    await new Promise(resolve => setTimeout(resolve, 63000))
    const after = await report()
    assert.equal(after.profile, 'custom')
    assert.deepEqual(after.actions, ['assess-performance', action])
    assert.deepEqual(after.pending, [])
    assert.deepEqual(rule(after, action), rule(before, action))
    for (const [id, mode] of saved) {
      assert.deepEqual(rule(after, id), { ...rule(before, id), mode, revision: 2 })
      assert.deepEqual(history(after, id), [['policy', mode, 2], initialPolicy])
    }
    assert.deepEqual(history(after, action), [['completed', 'automatic', 1], initialPolicy])
    assert.ok(after.history.find(e => e.action === action).metrics.events > 0)
    console.log('First automatic tick completed one audit and preserved denied, suggestion and approval policies')
  } finally {
    await panel.close()
  }
}

async function stageCycle() {
  for (const enabled of [false, true]) {
    const panel = await stagePanel({ actions: 'rebuild-index,audit-changes,mail-retry', enabled })
    let step = 'sign in'
    try {
      const call = await stageSession(panel)
      step = 'check feature access'
      const me = await call('/api/auth/me')
      assert.equal(me.status, 200)
      assert.equal(me.data.mfaMode, 'optional')
      assert.equal(me.data.opsAssistant, enabled ? true : undefined)
      const report = await call(api)
      assert.equal(report.status, enabled ? 200 : 403)
      console.log('Stage fixture, assistant ' + (enabled ? 'on' : 'off') + ', GET ' + report.status)
      if (!enabled) continue
      assert.deepEqual(report.data.actions, ['audit-changes', 'mail-retry', 'rebuild-index'])
      assert.equal(report.data.profile, 'custom')
      step = 'check origin and concurrent approvals'
      const selection = { action: 'rebuild-index' }
      assert.equal((await call(api + '/preview', selection, 'https://foreign.invalid')).status, 403)
      const review = await call(api + '/preview', selection)
      assert.equal(review.status, 200)
      const approval = { preview: review.data.preview, confirm: selection.action }
      const responses = await Promise.all([call(api + '/execute', approval), call(api + '/execute', approval)])
      assert.deepEqual(responses.map(r => r.status).sort(), [200, 409])
      console.log('Foreign origin refused, concurrent approvals returned 200 and 409')
      step = 'observe automatic evaluation'
      const action = 'audit-changes'
      const change = await call(api + '/policy', { action, mode: 'automatic', revision: 0, confirm: action })
      assert.equal(change.status, 200)
      step = 'check startup defaults and first-tick policy overrides in an independent fixture'
      await stageAutonomous()
      step = 'check the first scheduled audit under an explicit policy'
      const after = await call(api)
      assert.equal(after.status, 200)
      const completed = after.data.history.filter(e =>
        e.action === action && e.status === 'completed' && e.mode === 'automatic')
      assert.equal(completed.length, 1)
      assert.ok(completed[0].metrics.events > 0)
      console.log('One scheduled audit under an explicit policy without a cycle or run request')

      step = 'verify manual approval defaults and the proposal grant boundary'
      const mail = 'mail-retry'
      const findMail = data => data.policies.find(p => p.action === mail)
      const initial = findMail(report.data)
      assert.equal(initial.granted, true)
      assert.equal(initial.trigger, 'condition')
      assert.equal(initial.mode, 'approval')
      assert.equal(initial.revision, 0)
      assert.equal(initial.proposalsScheduled, false)
      const policy = (revision, scheduleProposals, action = mail) => ({
        action, mode: 'approval', revision, scheduleProposals, confirm: action,
      })
      const save = body => call(api + '/policy', body)
      assert.equal((await save(policy(0, true, 'restore-missing-config'))).status, 403)
      assert.equal((await save({ ...policy(0, true), confirm: mail + '-other' })).status, 403)
      assert.equal((await save(policy(0, true, 'rebuild-index'))).status, 400)
      for (const invalid of [null, 'true', 1]) assert.equal((await save(policy(0, invalid))).status, 400)
      step = 'verify explicit opt-in and refuse stale or identical policy submissions'
      const scheduled = await save(policy(0, true))
      assert.equal(scheduled.status, 200)
      assert.equal(scheduled.data.proposalsScheduled, true)
      assert.equal(scheduled.data.mode, 'approval')
      assert.equal(scheduled.data.revision, 1)
      assert.equal((await save(policy(0, false))).status, 409)
      assert.equal((await save(policy(1, true))).status, 409)
      const persisted = await call(api)
      assert.equal(persisted.status, 200)
      assert.deepEqual(findMail(persisted.data), { ...initial, revision: 1, proposalsScheduled: true })
      step = 'pause scheduling without revoking access, creating approvals or retrying mail'
      const paused = await save(policy(1, false))
      assert.equal(paused.status, 200)
      assert.equal(paused.data.proposalsScheduled, false)
      assert.equal(paused.data.revision, 2)
      const manual = await call(api)
      assert.equal(manual.status, 200)
      assert.deepEqual(manual.data.actions, report.data.actions)
      assert.deepEqual(findMail(manual.data), { ...initial, revision: 2 })
      assert.ok(!manual.data.pending.some(p => p.action === mail))
      const history = manual.data.history.filter(e => e.action === mail).sort((a, b) => a.revision - b.revision)
      assert.deepEqual(history.map(e => [e.revision, e.status, e.metrics.previousProposals, e.metrics.scheduledProposals]), [
        [1, 'policy', false, true], [2, 'policy', true, false],
      ])
      console.log('Stage fixture verified opt-in, revision guards, policy history and preserved approval permissions')
    } catch {
      throw new Error('Stage fixture failed during ' + step)
    } finally {
      await panel.close()
    }
  }
}

if (process.argv.includes('--stage-fixture')) {
  await stageCycle()
} else {
  const browser = await chromium.launch({ headless: !preview, executablePath: chromium.executablePath() })
  try {
    if (process.argv.includes('--rust')) {
      await reviewAndRun(browser)
    } else if (preview) {
      await openDemo(browser, {})
    } else {
      await openDemo(browser, { enabled: false })
      await openDemo(browser, { kind: 'reseller' })
      await openDemo(browser, { noGrants: true })
      await openDemo(browser, { hermes: 'no-result' })
      await openDemo(browser, { hermes: 'unavailable' })
      await openDemo(browser, { hermes: 'declined' })
      await openDemo(browser, { hermes: 'hostile' })
      await openDemo(browser, { hermes: 'suggestion' })
      await openDemo(browser, { hermes: 'suggestion', language: 'ar', theme: 'dark' })
      await openDemo(browser, { longTarget: true })
      await openDemo(browser, { firewall: { path: firewallPath, kind: 'rules', canConfirm: true } })
      await openDemo(browser, { firewall: { path: firewallPath, kind: 'flood', canConfirm: true } })
      await openDemo(browser, { firewall: { path: floodPath, kind: 'flood', canConfirm: true } })
      await openDemo(browser, { language: 'ar', theme: 'dark', firewall: { path: floodPath, kind: 'flood', canConfirm: false } })
      for (const language of ['en', 'ar']) {
        for (const theme of ['light', 'dark']) await openDemo(browser, { language, theme })
      }
    }
  } finally {
    await browser.close()
  }
}
