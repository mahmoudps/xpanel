// The browser half of the website. The page is complete without it; this copies the command, opens the license window and remembers the language.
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

const copy = document.getElementById('copy')
const label = copy.textContent
let timer = 0
copy.addEventListener('click', async () => {
  let said = copy.dataset.copied
  try { await navigator.clipboard.writeText(document.getElementById('command').textContent) } catch { said = copy.dataset.failed }
  copy.textContent = said
  document.getElementById('copy-state').textContent = said
  clearTimeout(timer)
  timer = setTimeout(() => { copy.textContent = label; document.getElementById('copy-state').textContent = '' }, 2500)
})

// Without this the link opens the license text itself; a click that asks for a new tab still does.
const license = document.getElementById('license')
document.getElementById('license-open').addEventListener('click', (event) => {
  if (event.ctrlKey || event.metaKey || event.shiftKey) return
  event.preventDefault()
  license.showModal()
})
license.addEventListener('click', (event) => { if (event.target === license) license.close() })
