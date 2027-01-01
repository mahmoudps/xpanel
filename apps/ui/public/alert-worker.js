// Shows the alerts the panel sends to this browser and opens the panel's page on a click. It keeps
// nothing and answers no request of a page.
self.addEventListener('install', () => self.skipWaiting())

self.addEventListener('push', event => {
  let alert = {}
  try {
    alert = event.data.json()
  } catch {
    // A push the panel did not write still has to show something.
  }
  event.waitUntil(self.registration.showNotification(alert.title || 'xPanel', {
    body: alert.body,
    tag: alert.tag,
    renotify: Boolean(alert.tag),
    data: alert.url,
  }))
})

async function open(path) {
  const page = new URL(typeof path === 'string' ? path : '/', self.location.origin)
  if (page.origin !== self.location.origin) return
  const windows = await self.clients.matchAll({ type: 'window', includeUncontrolled: true })
  const shown = windows.find(w => new URL(w.url).pathname === page.pathname)
  await (shown ? shown.focus() : self.clients.openWindow(page.href))
}

self.addEventListener('notificationclick', event => {
  event.notification.close()
  event.waitUntil(open(event.notification.data))
})
