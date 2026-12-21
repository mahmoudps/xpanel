# Shared interactive controls

xPanel, xWHM and xMail use the same controls. These behaviors apply in English and Arabic, with both themes.

## Choosing an item

- Open the searchable picker with Enter or Space. Type part of a name, description or identifier. Punctuation in identifiers matters. An exact account ID appears before a partial match.
- Move through matches with the arrow keys. The search field retains focus while the active result scrolls into view. Enter selects it. Escape or Close leaves the current selection unchanged. The check mark identifies the saved choice, while the outline identifies the keyboard target.
- Tab lists start on an enabled tab unless the page controls the selection. Arrow navigation follows the page direction. Long labels wrap in menus and open lists.
- A field can show both an error and supporting instructions. Password visibility ends when focus leaves the control, when the window loses focus or when Escape is pressed.

## Confirming a change

Only a risky action asks first: a deletion, weaker protection or lost access, an interruption of a working service, or a change that overwrites data. The dialog names the item, says what happens and whether it can be undone, and one click confirms it. Nothing is typed. Cancel receives initial focus. Other actions run at once, and the message that follows offers **Undo** where the page can reverse them.

Wait while a confirmation is pending. The dialog blocks a second submission and dismissal during that request. If the server reports an unverified outcome, a changed state or a need for verification, close the dialog and check the current server state before starting another operation. The dialog does not issue a retry. Closing a dialog or drawer restores focus to its opener when available.

## Schedules and wizards

A schedule has five fields in order — minute, hour, day of month, month and day of week. Choose a preset or edit the fields. Clear a field to replace it, or enter `*` explicitly for every value. Raw expressions with missing or extra fields remain editable and show a count warning. Arabic and Persian numerals convert to ASCII. The summary describes the expression. The server validates the actual schedule.

The wizard moves focus to the heading after a step change. Checks wait 300 ms after the last input change. A page providing a preflight check must include each relevant input in its `preflightKey`. A changed key aborts the previous check and discards late answers. Pages with a required preview use `useWizardReview` to bind the displayed details and submitted revision to the same selection. Pass the supplied signal to the preview request and to `publish`. Include only the reviewed inputs in the key. Keep passwords and other credentials out of it. Review cancellation never cancels a submitted mutation. The server still validates permissions and revisions.

Running jobs show an indeterminate indicator unless the caller supplies a finite percentage from 0 to 100. Check the job status for completion or failure. Account creation uses the returned account identity or the same operation ID throughout polling. Unrelated job events cannot update its progress. If polling ends without confirmation, check Jobs and the account list before retrying. The account capacity indicator reports when no post-creation count was measured.

The application installer checks the selected domain, path and catalog revision. The addon conversion wizard requires the current plan and a conflict-free preview before applying. Server role changes require a review of the current saved revision. Service Manager handles roles whose settings were saved without switching their services.

## Reviewing restores

1. Pick an account and archive. Inspect the components or browse the files. Changing either selection clears previous results. A component inventory can include an archive digest while its integrity remains unverified. File browsing requires a verified listing.
2. Select the components explicitly. Mailboxes and zones must exist on the server. Review database and zone names carefully because restoring their archived contents changes live data. The server checks the inspected archive digest for these changes.
3. For mail, check the batch size and the remaining messages. A current preview must include the same mailbox names, an available writer, sufficient quota and messages to add. If all messages already exist, deselect the mailboxes before restoring other components. For files, review each destination and whether the file will be kept, replaced or restored. A refused path or insufficient quota blocks submission.
4. Submit once. The result must account for the reviewed changes. If another mail batch remains, review it and submit separately. Database and DNS selections clear after their restore. If a batch succeeded and a later step failed, check the current state and inspect the archive again before choosing what still needs recovery.

## Verification

Run the focused checks from the repository root.

```sh
pnpm --filter @xpanel/ui exec vitest run src/__tests__/interactive-controls.test.tsx src/__tests__/wizard-review.test.ts src/__tests__/select.test.tsx
```

For browser verification use synthetic accounts and a local test fixture at 320, 390 and 1280 pixels in each language and theme. Check keyboard navigation, the password toggle, long identifiers in the picker, menu-to-dialog focus return and Escape. Hold a simulated confirmation open, respond with an unverified outcome and check that another submission is blocked. Change a wizard input while a check is running and resolve the older request last. Verify that only the current answer appears.

With restore requests intercepted, replace one selected mailbox with another while keeping the same count. Verify that submission stays disabled until the matching preview arrives. Reject a file destination, change the destination, then return a stale revision. Check that the stale response cannot complete a restore. Simulate a partial mail batch and ensure another batch does not repeat the database or DNS changes.
