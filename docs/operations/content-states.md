# Reading workspace states

The account panel, server panel and mailbox share headings, notices, measurements and
notifications. Breadcrumbs lead to parent pages. The last item identifies the current
page. A lone unlinked breadcrumb that repeats the heading is omitted. Long names
and actions wrap inside their region.

## Loading and updating

A table announces loading once. Its placeholders describe the layout and carry no
counts or progress. An empty view shows the supplied explanation and available
actions. A filtered table can offer **Clear all** without creating records.

**Not available on this server** identifies a missing prerequisite. Read the detail
before trying another operation. A failed read can offer **Retry**. An **Outcome unverified**
warning means the server did not confirm the result. Inspect the current state before
repeating a change. If the page itself cannot render, **Reload page** opens it again
and unsaved edits may be lost.

If another session changes settings during editing, review your edits before choosing
**Discard edits and load latest**. This replaces the draft with the latest saved
values already received by the form. It does not submit a write.

## Measurements and notifications

Each measurement keeps its label, value, optional badge and supporting text together.
A line follows sample order from the first value to the last. A dot marks the final
sample, including a measurement with just one sample. Assistive technology can read
the first, last, lowest and highest values. An empty or invalid series has no plotted
line. A missing measurement must never be supplied as zero.

Notifications appear newest first, with room for five. Hovering or focusing a
notification pauses automatic dismissal. **Escape** closes the focused notification.
A failure stays until dismissed or displaced by newer messages unless the caller
sets a duration. **Undo** waits for its operation and accepts only one click while
pending. If the operation rejects, check the affected item before taking another
action. The notification cannot repeat an unverified undo.

## Verification

Run `pnpm --filter @xpanel/ui test src/__tests__/content-states.test.tsx` for the
rendered state contracts. In a disposable browser fixture, use the keyboard to reach
a notification, wait past its normal timeout, then close it with **Escape** and check
the focus destination. Exercise an undo with a delayed response and a rejected
response. Check both languages and themes at 320, 390 and 1280 pixels, including
long domain names, a server change during editing and a slow table load.
