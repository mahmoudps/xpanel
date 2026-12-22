import assert from 'node:assert/strict'
import { fileURLToPath } from 'node:url'
import { join } from 'node:path'
import { build } from 'vite'
import tailwindcss from '@tailwindcss/vite'

const root = fileURLToPath(new URL('../', import.meta.url))
const entry = join(root, 'src/table-fixture.tsx')
process.env.PLAYWRIGHT_BROWSERS_PATH ??= join(root, '../../.tools/playwright-browsers')
const { chromium, expect } = await import('@playwright/test')

// Compile only the component and the production tokens in memory. No portal build or server.
const fixture = `
  import { createRoot } from 'react-dom/client'
  import { I18nProvider, loadCatalog, resolveInitialLocale } from './lib/i18n.tsx'
  import { DataTable } from './components/DataTable.tsx'
  import './tokens/tokens.css'

  const rows = Array.from({length: 52}, (_, i) => ({id: String(i + 1), name: 'Site ' + (i + 1)}))
  const columns = [
    { id: 'name', header: 'Site', mobileRole: 'primary', cell: r => r.name, sortValue: r => Number(r.id) },
    { id: 'domain', header: 'Domain', mobileRole: 'secondary', cell: r => <bdi dir="ltr">{r.id}.long-domain.example.test</bdi> },
    { id: 'disk', header: 'Disk', mobileRole: 'metric', cell: r => <bdi dir="ltr">{r.id} MiB</bdi> },
    { id: 'users', header: 'Users', mobileRole: 'metric', cell: r => <bdi dir="ltr">{r.id}</bdi> },
    { id: 'actions', header: 'Actions', mobileRole: 'actions', cell: () => <button type="button">View</button> },
  ]
  await loadCatalog(resolveInitialLocale())
  const root = createRoot(document.querySelector('main'))
  window.refreshRows = count => root.render(<I18nProvider>
    <DataTable rows={rows.slice(0, count)} searchable={count > 10} columns={columns} pageSize={5} selectable getRowId={r => r.id} getRowLabel={r => r.name}
      bulkActions={[{id:'review', label:'Review', onAction: selected => window.chosen = selected.map(r => r.id)}]} />
  </I18nProvider>)
  window.refreshRows(52)
`
const [bundle] = await build({
  root, configFile: false, publicDir: false, logLevel: 'error', define: { 'process.env.NODE_ENV': '"production"' },
  plugins: [tailwindcss(), { name: 'table-fixture', resolveId: id => id === entry ? id : null, load: id => id === entry ? fixture : null }],
  build: { write: false, lib: { entry, formats: ['es'] }, rolldownOptions: { output: { codeSplitting: false } } },
})
const script = bundle.output.find(asset => asset.type === 'chunk').code
const styles = bundle.output.find(asset => asset.fileName.endsWith('.css')).source
const browser = await chromium.launch({ executablePath: chromium.executablePath() })
try {
  const page = await browser.newPage({ offline: true, serviceWorkers: 'block' })
  const errors = []
  page.on('pageerror', err => errors.push(err.message))
  page.setDefaultTimeout(4000)
  await page.route('**/*', route => {
    const path = new URL(route.request().url()).pathname
    if (path === '/') return route.fulfill({ contentType: 'text/html', body: '<!doctype html><title>Table</title><main class="p-4"></main>' })
    if (/^\/fonts\/plex\/[\w.-]+\.woff2$/.test(path)) return route.fulfill({ path: join(root, 'public', path) })
    return route.abort()
  })
  for (const language of ['en', 'ar']) {
    await page.goto('https://table.invalid/?lang=' + language)
    await page.addStyleTag({ content: styles })
    await page.addScriptTag({ type: 'module', content: script })
    await page.addScriptTag({ path: fileURLToPath(import.meta.resolve('axe-core/axe.min.js')) })
    await page.locator('tbody tr').first().waitFor()
    await expect(page.locator('html')).toHaveAttribute('dir', language === 'ar' ? 'rtl' : 'ltr')
    await page.evaluate(() => document.fonts.ready)
    for (const theme of ['light', 'dark']) {
      await page.evaluate(t => document.documentElement.dataset.theme = t, theme)
      for (const width of [320, 390, 1280]) {
        await page.setViewportSize({ width, height: 844 })
        const geometry = await page.evaluate(() => {
          const cells = [...document.querySelectorAll('tbody tr:first-child td')].map(td => td.getBoundingClientRect())
          const overlap = cells.some((a, i) => cells.slice(i + 1).some(b =>
            a.x < b.right && a.right > b.x && a.y < b.bottom && a.bottom > b.y))
          const overflow = [document.documentElement, ...document.querySelectorAll('.ds-table-card, .ds-table-wrap, tbody td')]
            .some(el => el.scrollWidth > el.clientWidth + 1)
          return { overlap, overflow, height: document.body.scrollHeight }
        })
        console.log(language, theme, width, geometry)
        assert.equal(geometry.overlap, false)
        assert.equal(geometry.overflow, false)
        const violations = await page.evaluate(async () => {
          const report = await window.axe.run(document.querySelector('main'), {
            runOnly: { type: 'tag', values: ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'] },
          })
          return report.violations.map(v => `${v.id}: ${v.nodes.map(n => n.html).join(" ")}`)
        })
        assert.deepEqual(violations, [])
      }
    }

    const pageSize = page.getByRole('combobox', { name: /Rows per page|الصفوف في الصفحة/ })
    const jump = page.getByRole('spinbutton', { name: /Go to page|الانتقال إلى الصفحة/ })
    const region = page.locator('[data-bulk-bar]')
    const search = page.getByRole('searchbox')
    const selections = page.locator('[data-row-select]')
    const pageCheck = page.getByRole('checkbox', { name: /Select all rows|تحديد كل الصفوف/ })
    await expect(pageSize).toHaveValue('5')
    await selections.first().check()
    await selections.nth(3).click({ modifiers: ['Shift'] })
    assert.equal(await pageCheck.evaluate(input => input.indeterminate), true)
    await jump.fill('11')
    await jump.press('Enter')
    await expect(selections).toHaveCount(2)
    await jump.fill('12')
    await jump.press('Enter')
    await expect(jump).toHaveValue('11')
    await pageCheck.check()
    await region.getByRole('button', { name: 'Review' }).click()
    assert.deepEqual(await page.evaluate(() => window.chosen), ['1', '2', '3', '4', '51', '52'])
    await search.fill('Site 30')
    await expect(region).toHaveCount(0)
    await expect(jump).toHaveCount(0)
    await expect(selections).toHaveCount(1)
    await search.press('Escape')
    await expect(search).toHaveValue('')
    await expect(search).toBeFocused()
    await pageSize.selectOption('25')
    await expect(selections).toHaveCount(25)
    await page.locator('.ds-table-wrap').evaluate(element => { element.scrollTop = 300 })
    await page.getByRole('button', { name: /Next page|الصفحة التالية/ }).click()
    await expect(jump).toHaveValue('2')
    assert.equal(await page.locator('.ds-table-wrap').evaluate(element => element.scrollTop), 0)

    await page.setViewportSize({ width: 320, height: 844 })
    await page.getByRole('combobox', { name: /Sort by|ترتيب حسب/ }).selectOption('name')
    await page.getByRole('button', { name: /Descending|تنازلي/ }).click()
    await expect(jump).toHaveValue('1')
    await expect(page.locator('tbody [data-cell="primary"]').first()).toHaveText('Site 52')
    await pageCheck.check()
    await expect(region).toHaveAccessibleName(/25/)
    await page.setViewportSize({ width: 1280, height: 844 })
    await expect(page.locator('th[aria-sort="descending"]')).toHaveCount(1)
    await expect(pageCheck).toBeChecked()
    await search.fill('Site 8')
    await page.evaluate(() => window.refreshRows(10))
    await expect(selections).toHaveCount(1)
    await expect(search).toHaveValue('Site 8')
    await search.press('Escape')
    await expect(selections).toHaveCount(10)
    await expect(search).toHaveCount(0)
  }
  assert.deepEqual(errors, [])
} finally {
  await browser.close()
}
