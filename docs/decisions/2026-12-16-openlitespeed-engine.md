# OpenLiteSpeed as the web engine, 2026-12-16

Root switches the origin engine on the Web Server page's Engine tab (`PUT /api/server/settings` with `engine`). Nginx stays the edge for both engines; Apache or OpenLiteSpeed listens on the loopback backend port behind it.

## Install

The distribution repositories ship no OpenLiteSpeed and the installer adds no vendor repository, so a new server installs with Apache (`install_configuration` refuses `openlitespeed` with `reason: host_gated`). On a host with the LiteSpeed repository configured, the Web Stack tab's `openlitespeed-lsphp` profile installs `openlitespeed` and the `lsphpNN` packages through the package manager after its simulation; without the repository the preview is refused as `host_gated`: on Debian and Ubuntu with the message of the simulation, on Enterprise Linux with the names of the packages no source of the server offers (`dnf repoquery`; when it does not answer within 15 seconds, the installation gives the answer). The `lsphpNN` modules every site may need (curl, intl, opcache and, on Enterprise Linux, gd, mbstring, xml, zip and others) are packages of their own and are installed with them. The job looks for the modules with the command line PHP beside `lsphp`, stops the engine its package started, and leaves it off until the switch.

## Switch

- **Installed first.** A switch to OpenLiteSpeed asks the agent (`GET /host/services/openlitespeed`). An engine that is not installed is refused with `ENGINE_UNAVAILABLE`, `reason: host_gated`, before anything is saved.
- **One generation.** The saved engine renders `/usr/local/lsws/conf/httpd_config.conf` (server base, the `xpanel-backend` listener on `127.0.0.1:<backendPort>` mapping every site name, each account's `lsphp` external processors and virtual hosts) and one `conf/vhosts/<site>/vhconf.conf` per site. The packaged file is replaced, so its sample listener and vhost never serve. Apache vhosts and the PHP-FPM pools leave the generation and their units stop as obsolete.
- **PHP.** OpenLiteSpeed serves PHP only through lsphp: every PHP site runs `lsphp` as the account (`extUser`/`extGroup`, `setUIDMode 2`, `restrained 1`), with the plan's worker cap and the server php.ini under the site's own values. The domain keeps its saved handler; Apache serves it again after a switch back, and serves a site saved for lsphp with PHP-FPM.
- **Test and handoff.** `lshttpd -t` tests the whole configuration. It ends with an error when `/dev/shm/ols`, the memory folder of a running engine, is missing, as it is after every restart of a server on Apache, so the change makes that folder before the test. Post-actions stop and disable the other engine when its unit is installed, then enable, start and reload (graceful restart) the engine.
- **Rollback.** A failed generation restores its files into the folders it emptied, which keep their owner and mode because an emptied folder goes only once the generation is applied, restarts the units it stopped as obsolete, and brings back the engine it stopped when that engine was running before. The API then restores the saved `server.json`, so the answer says the change was not saved (`stateChanged: false`) and no later apply repeats the failure.

## Known limits

- lsphp processes are spawned by OpenLiteSpeed, so they run as the account's user but in the `lshttpd` service's cgroup, not in the account slice that PHP-FPM pools use.
- The OpenLiteSpeed WebAdmin console (`admin_config.conf`, port 7080) stays as packaged, on every address. While the server runs this engine the firewall drops that port for everything but the server itself, also when the firewall rules are off.
