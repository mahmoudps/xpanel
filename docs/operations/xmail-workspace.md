# Reading and composing in xMail

Open **Inbox** to read the current folder. On wide screens folders, messages and the
reader share the workspace. At intermediate widths use the folder selector above the
list and reader. On a phone, choose a row to move focus to the reader below the list.
**Back to messages** returns to the selected row, or to the search box if a filter
has removed the row. Opening a folder leaves the reader closed. Choose a message
or follow a direct message link to open it. A refresh preserves the open message
while its UID and mailbox generation still match. If it disappears from the
refreshed list, the reader closes without opening the next message.

## Counts and search

A successful read can report zero messages. While waiting for a list or after a
failed read, the workspace omits the count, selection controls and reader. A host
prerequisite is shown with the server's explanation. Refresh after resolving it.

Typing narrows loaded messages by sender, subject or preview. Submit the search to
query the folder on the server. **Clear search** reloads the folder. The five
filters apply to loaded rows. If folder headers omit attachment data, the attachment
filter shows confirmed matches and explains the missing coverage. Opening a message
can confirm its attachments for the current folder and message identity. Changing a filter clears the bulk selection.
**Load older** appends the next page. The displayed count reflects the visible
rows and the total returned for the folder or server query. An empty server result
means no matches, even when the folder itself contains messages.

In **Preferences**, choose 25, 50 or 100 messages per page and UTC or local time.
Folder reads use the mailbox preference when available. Server search is limited
to 50 results per request. A missing quota limit does not establish unlimited storage.

## Messages and settings

Opening a message in the folder reader can mark it read. A search result uses a
separate preview that keeps the unread flag. A visible Inbox checks the first
page every 30 seconds even when no mail events arrive. This check can notify you
about [display reports](read-receipts.md) without replacing loaded older pages or
a quick reply in progress. Hidden tabs, active server searches and pending
mailbox operations defer the check. Remote images require an explicit choice. Display reports
and read receipt requests remain separate from delivery and opening a message
sends no receipt.

In the editor, press Enter, comma or semicolon to finish an address. Revealing
Cc and Bcc moves focus to Cc. The local checklist can flag a visible copy of a
Bcc recipient. An invalid send moves focus to the first issue. Review the
selected identity and the request size before submitting. If the submission
result is uncertain, check **Sent** before trying again. The editor keeps its
contents and blocks another send. Returning to the inbox from the editor menu
asks before discarding a populated draft.

Add each notification address before saving preferences. If saved settings
change during editing, review your edits before discarding them and loading
the latest values. A stale folder list needs a refresh before folder changes.
When clipboard access fails in device setup, select and copy the value manually.

## Offline verification

Run `node tests/ui/xmail-workspace.mjs` against the built SPA, optionally with
`XPANEL_UI_DIST` pointing to its directory. The test intercepts requests, blocks
external traffic and fails on writes. It checks host-gated reads, paging,
filtering, search, keyboard focus and compose validation in Arabic and English
with both themes. It measures scroll height, horizontal overflow and axe findings.
Use `node tests/ui/mail-receipts.mjs` for the separate simulated receipt and
draft-to-send journey. Neither fixture exercises a mail server.
