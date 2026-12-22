// What the header's alerts button reads on every signed-in page: no open alert, nothing unread.
const alerts = { alerts: [], counts: { firing: 0, acknowledged: 0, resolved: 0 }, evaluatedAt: null }

export const headerAlertReplies = {
  '/api/alerting/alerts': alerts,
  '/api/account/alerting/alerts': alerts,
  '/api/admin/notifications': { items: [], unread: 0 },
}
