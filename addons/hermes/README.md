# Hermes grants

`activate.py` gives the [Ops Assistant](../../docs/OPERATIONS.md#xpanel-ops-assistant) its actions on
one server and takes them back. It installs no model, service or user. Hermes asks the AI provider
connected in xWHM, as described in [Hermes](../../docs/operations/hermes.md).

Run it as root from a root-owned copy, for example `/usr/local/lib/xpanel-hermes/activate.py`.

| Command | Effect |
|---|---|
| `enable` | Grants every action the active release supports, on automatic. |
| `enable --actions linux-health,analyze-logs,hermes-review` | Grants only these names. The list holds 1 to 96 distinct names and includes `hermes-review`. |
| `enable --default-mode approval` | New grants wait for approval. Saved policies keep their mode. |
| `status` | Checks the two files and the API, and prints the number of actions. |
| `disable` | Moves the two files to `/etc/xpanel/hermes-retired-*` and restarts the API. |

Without `--actions` the list comes from `xpanel-api --list-ops-actions` and the service controls of
`xwhmapi GET /api/server/service-manager`. It stays fixed until the next `enable`, so an upgrade
never adds a grant. To take the actions of a new release, run `disable` and then `enable`.

The tool writes `/etc/xpanel/hermes-actions.env` (mode 600) and the drop-in
`/etc/systemd/system/xpanel-api.service.d/70-xpanel-hermes.conf`. It refuses files it did not write
and files that were edited. A failed activation restores the previous API configuration.

Run `python3 -B addons/hermes/test_activate.py` to test the file transitions with a simulated
service manager.
