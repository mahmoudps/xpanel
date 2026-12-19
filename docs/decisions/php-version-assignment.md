# PHP version assignment on the xWHM PHP page

Date: 2026-12-19. The owner found PHP version assignment hard to use: a typed account username, a version
and one button above a read-only table, changing a whole account at once. This note records what other
panels do and the flow xPanel uses instead.

## What other panels do

- cPanel, WHM MultiPHP Manager (docs.cpanel.net, `multiphp-manager-for-whm`): one table of domains with the
  columns Domain, Account, PHP Version and PHP-FPM. Each row has its own version menu. Ticking rows offers
  "Set PHP Version" for all of them at once, plus "Set Inherit" and "Disable PHP-FPM". A domain set to
  "Inherit" takes its version from the domain or level above it; the system default applies to new
  accounts and to domains that inherit. The account column is shown, not used to filter.
- Plesk and DirectAdmin: the version is chosen per domain (Plesk hosting settings, DirectAdmin domain
  setup), never by typing an account name.

The shared pattern: the version belongs to the domain, is changed where the domain is listed, and many
domains are changed by selecting them.

## The flow in xPanel

Tab "Domain assignments" is one table (`php-domain-assignments.tsx`):

- Columns: Domain, Account, PHP version, Handler, FPM pool. The PHP version cell is a menu of the versions
  with PHP-FPM on this host; the server default is labelled "PHP X.Y (default)". A domain on a version without
  PHP-FPM shows it as "PHP X.Y (no FPM)", which cannot be chosen again.
- Changing a row's menu moves that domain at once, without a dialog; a toast names the domain and version.
- Row checkboxes select domains. Only while at least one row is selected, the bulk bar shows
  "Set PHP version", a version menu and Apply. Ten domains or more ask for confirmation first; the selection
  clears after a successful change. The toast says how many domains moved, or that they already ran it.
- The toolbar filters domains by account and name. Changing either filter clears the selection and goes
  to the first page. Paging and sorting preserve the selection. The header checkbox selects this page only.
- To move every domain of an account, choose the account, clear the search and select a row or the page.
  Choose "Select all matching domains" in the bulk bar to include the other pages. Check the selected
  count, choose the PHP version and apply. The confirmation counts the selected names, including those
  on other pages. Deselecting any domain excludes it from both the count and the request. Cancel sends
  nothing. The page always submits the selected names, so newly added domains are never included implicitly.
- A refusal (stale host revision, a version without PHP-FPM, a domain that is gone) shows above the table
  with the server's reason, in the reader's language; the table reloads after every attempt so it never shows
  a value that was not saved. Without a host observation (`revision` unknown) every control is disabled.

The typed-username form is removed; there is no second way to assign from this page.

## No inherited version

Every xPanel domain stores its own PHP version (`PhpSettings.version`), and the default version is copied to
a domain when it is created (`scope: new-domains-only`). There is no "inherit" state, so the table shows the
version each domain really runs and marks the default only in the menu. Adding cPanel's inherit (a domain
that follows the default when it changes) would change the state model, the agent's pool rendering and the
migrations; it is not part of this change.

## API

`POST /api/server/php/assign` (root only, audited as `server.php.write`) takes `version`, `expectedRevision`
(the host PHP observation the page read) and exactly one of:

- `domains`: domain names; each must exist and run PHP, or nothing is saved (404 / 400 naming the domain).
- `account`: every PHP domain of that account.

Sending both or neither is refused (400). The version must have PHP-FPM on the host (412). The reply lists
`changed` and `unchanged` domain names; domains already on the version are left as they are.
