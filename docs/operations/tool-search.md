# Find a tool or action

Open search from the header of xPanel, xWHM or xMail. The same search works in both interfaces.
Press **Ctrl+K** or **Command+K** to open or close it. Close an open dialog or navigation drawer first.

- Search by the Arabic or English page title, section, tool ID or route. For example, `php fpm`
  matches `PHP-FPM`. Words can appear in any order. A query starting with `/` preserves
  the order and separators of the route fragment. Arabic vowel marks, common spelling variants,
  letter case and Arabic or Latin digit forms do not affect matching.
- An exact title or route appears before title prefixes and other matches. The section under each
  title distinguishes similar tools. The result count includes actions.
- Use **Down** and **Up** to move through the results, wrapping at the ends. **Enter** runs the
  highlighted choice. You can also select a result directly. **Home**, **End** and text selection
  shortcuts keep their normal editing behavior.
- **Escape** or the close button returns focus to the previous control when available.
  Opening search again starts with an empty query and the first result selected.

The list scrolls within the dialog. It includes every page supplied by the current shell after
permission filtering. Searching another language uses those same page IDs and keeps the selected
interface language. The language switch appears only when the server offers the other language.
In the tools interface, selecting an overview opens that page directly.

Filtering runs locally. A match grants no additional access. The destination keeps its own
authorization and availability checks.

Eligible xPanel and xWHM sessions can open the account form with **Change password**. In xMail,
**Password & security** opens the mailbox settings. Team and impersonation sessions have no shortcut
to the account password form. Use the quick actions to switch theme, change display density,
switch language when available, or sign out.

## Verification

Run `pnpm --filter @xpanel/ui exec vitest run src/__tests__/command-palette.test.tsx` for focused
matching, ordering and accessibility assertions. Browser coverage in `tests/ui/playwright-spa-smoke.mjs`
checks opening, route filtering, accessibility and Escape. The sign-out interaction is covered in
`tests/browser/acceptance.mjs`.
