# Finding and selecting table rows

The shared xPanel, xWHM and xMail tables search and sort the rows supplied by the page.
Changing the search returns to the first page and clears the selection. Escape or the clear
button removes the search and returns focus to the search field when it remains available.
If a refresh leaves too few rows for the page to offer search, the field stays visible until
you clear the active filter.

On a desktop, use a column heading to sort. On a phone, choose the column above the first
row and use the arrow to reverse the order. The phone layout keeps the record name and its
reference together, with values opposite and actions below. Additional values occupy their
own cells. Resizing keeps the sort and selection.

The selection checkbox above the rows applies to the current page. Shift-click a second
checkbox to extend a selection or clear a range on that page. Paging and sorting retain
selected records by ID. Review the count in the action bar before running a bulk action.

For multiple pages, enter a page number and press Enter or leave the field. Escape cancels
an edit. Invalid page numbers keep the current page. Changing the page size starts at the
first row. Tables show at most 25 rows at a time.

## Offline check

Run `node apps/ui/scripts/test-table-navigation.mjs` with the workspace dependencies and
Playwright Chromium installed. It renders a sample table in memory, checks keyboard actions
and selected IDs, and measures English and Arabic rows at 320, 390 and 1280 pixels in light
and dark themes. It does not contact a server or write the portal bundle.
