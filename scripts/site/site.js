// The browser half of the website. The pages are complete without it; this copies commands, opens the license window and remembers the language.
const LOCALE_STORAGE_KEY = 'xpanel_ui_locale'
const store = {
  get() { try { return localStorage.getItem(LOCALE_STORAGE_KEY) } catch { return null } },
  set(locale) { try { localStorage.setItem(LOCALE_STORAGE_KEY, locale) } catch { /* storage refused */ } },
}
const language = document.getElementById('language')
const wanted = store.get() ?? (navigator.language || '').split('-')[0]
// The address without a language opens in the visitor's own; the link in the header changes it for good.
if (document.documentElement.lang === 'en' && wanted === 'ar') location.replace(language.href + location.hash)
language.addEventListener('click', () => store.set(language.dataset.locale))

for (const button of document.querySelectorAll('.copy')) {
  const label = button.textContent
  const frame = button.closest('.code')
  const state = frame.querySelector('[role="status"]')
  let timer = 0
  button.addEventListener('click', async () => {
    let said = button.dataset.copied
    const shown = [...frame.querySelectorAll('pre')].find((block) => block.offsetParent)
    try { await navigator.clipboard.writeText(shown.textContent) } catch { said = button.dataset.failed }
    button.textContent = said
    state.textContent = said
    clearTimeout(timer)
    timer = setTimeout(() => { button.textContent = label; state.textContent = '' }, 2500)
  })
}

// Without this the link opens the license text itself; a click that asks for a new tab still does.
const license = document.getElementById('license')
document.getElementById('license-open').addEventListener('click', (event) => {
  if (event.ctrlKey || event.metaKey || event.shiftKey) return
  event.preventDefault()
  license.showModal()
})
license.addEventListener('click', (event) => { if (event.target === license) license.close() })
