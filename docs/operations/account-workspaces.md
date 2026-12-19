# Account workspaces

The xPanel account overview only links to pages the current account can open.
An unreadable certificate expiry is shown as unknown. If a refresh fails, reload
the view before making changes. Retry controls stay busy until the read settles.

## Mail and resources

For one hosted domain, use **Check domain** at the top of Email Deliverability.
The row retains details and any eligible repair. An existing result filter can
still be cleared. Multiple domains also have search, sorting, selection and
batch checks. The running indicator identifies the current batch. A DNS check
does not establish inbox placement or TLS status.

Quota meters require both a measured amount and a positive finite limit.
Zero usage has a zero meter. Missing readings and unlimited allowances have
no percentage. The Resources page shows the slice name supplied by the host.
Partial folder scans are marked incomplete and omit the overall total.

## File editor

The drawer shows the requested path during loading. A failed initial read
leaves the editor unavailable. Retry with **Reload** or choose a supported
encoding. Closing, reloading or changing the encoding asks for confirmation
when edits are pending. A failed reload keeps the draft. Closing the drawer
invalidates outstanding reads.

The editor compares the last read with the current file before writing. It
locks the draft during the save and checks the path and content again before
showing success. On a conflict, copy any edits you need before discarding the
draft and inspecting the server copy. This check cannot prevent another writer
from modifying a file between requests.

## Verification

Run `pnpm --filter @xpanel/ui exec vitest run src/__tests__/account-workspaces.test.tsx`.
For a browser check, use a disposable account file. Make an edit, cancel
discard on Escape and on encoding change, then verify the draft still appears.
Delay the read for one file, close it and open another. The late response must
leave the second file unchanged. Check the drawer actions at 320, 390 and
1280 pixels in both directions and themes.
