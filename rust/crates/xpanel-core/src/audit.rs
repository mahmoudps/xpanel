//! Audit action labels, bilingual HTML formatting, and secret redaction
//! matching `packages/core/src/audit-labels.ts` and `packages/core/src/rules/audit.ts`.

use crate::i18n::{Locale, translator};
use crate::validation::is_uuid;
use regex::Regex;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::sync::OnceLock;

pub const REDACTED: &str = "[REDACTED]";
pub const MAX_AUDIT_STRING: usize = 2048;
pub const MAX_AUDIT_DETAIL_BYTES: usize = 32 * 1024;
pub const RECORDED_EVENT_MSGID: &str = "Recorded event";

/// Returns the canonical gettext msgid (or context-qualified key) for a known audit action.
pub fn audit_label_msgid(action: &str) -> Option<&'static str> {
    match action {
        "account.announcement.dismissed" => Some("Dismissed an announcement"),
        "account.application.install" => Some("Installed an application"),
        "account.application.remove" => Some("Removed an application"),
        "account.application.update" => Some("Updated an application"),
        "account.bandwidth.relieved" => {
            Some("Relieved an account from its bandwidth limit until 00:00 UTC")
        }
        "account.bandwidth.reset" => Some("Reset a custom bandwidth limit to the package value"),
        "account.bandwidth_limit_lifted" => Some("Lifted the bandwidth limit page for an account"),
        "account.bandwidth_limited" => {
            Some("Served the bandwidth limit page for an account over its monthly limit")
        }
        "account.bandwidth_relief.configuration_failed" => {
            Some("Bandwidth relief failed on the host")
        }
        "account.contact.updated" => Some("Updated an account contact"),
        "account.create.configuration_failed" => Some("Account creation failed on the host"),
        "account.cron.mailto_cleared" => Some("Cleared the cron notification address"),
        "account.cron.mailto_updated" => Some("Updated the cron notification address"),
        "account.database-import" => Some("Imported a dump into a database"),
        "account.database-snapshot.create" => Some("Took a database snapshot"),
        "account.database-snapshot.delete" => Some("Deleted database snapshots"),
        "account.database-snapshot.restore" => Some("Restored a database snapshot"),
        "account.database-snapshot.schedule" => Some("Changed the snapshot schedule of a database"),
        "account.database.charset_updated" => Some("Updated database character set and collation"),
        "account.db_remote_access.post" => Some("Updated remote database hosts"),
        "account.desired.created" => Some("Requested an account"),
        "account.desired.suspended" => Some("Requested a suspension"),
        "account.desired.unsuspended" => Some("Requested an unsuspension"),
        "account.desired.updated" => Some("Requested an account update"),
        "account.directory_privacy.saved" => Some("Saved directory privacy"),
        "account.domain.force_https_updated" => Some("Updated Force HTTPS redirect for a domain"),
        "account.domain.primary_renamed" => Some("Renamed the account primary domain"),
        "account.domain.redirect_updated" => Some("Updated domain HTTP redirect rules"),
        "account.domains.force_https" => Some("Updated Force HTTPS redirect for a domain"),
        "account.domains.redirect" => Some("Updated domain HTTP redirect rules"),
        "account.edge_cache.disabled" => Some("Turned the website response cache off"),
        "account.edge_cache.enabled" => Some("Turned the website response cache on"),
        "account.edge_cache.post" => Some("Changed the website response cache"),
        "account.edge_cache.purged" => Some("Purged the website response cache"),
        "account.email.connect_devices_sent" => {
            Some("Sent mail client setup instructions for a mailbox")
        }
        "account.enhancement.assigned" => Some("Assigned an account enhancement"),
        "account.enhancement.unassigned" => Some("Removed an account enhancement"),
        "account.git.checkout" => Some("Changed a repository branch"),
        "account.git.clone" => Some("Cloned an account repository"),
        "account.git.deploy" => Some("Deployed an account Git commit"),
        "account.git.init" => Some("Initialized an account repository"),
        "account.git.pull" => Some("Requested a repository update"),
        "account.git.register" => Some("Registered a Git repository"),
        "account.git.release" => Some("Released a Git repository"),
        "account.git.remove" => Some("Removed a repository registration"),
        "account.git.rollback" => Some("Rolled back an account Git deployment"),
        "account.git.webhook" => Some("Triggered an account Git deployment via webhook"),
        "account.git.webhook-rotate" => Some("Rotated a Git deployment webhook secret"),
        "account.images" => Some("Processed images"),
        "account.images.convert" => Some("Converted images"),
        "account.images.scale" => Some("Resized an image"),
        "account.images.thumbnail" => Some("Made thumbnails"),
        "account.ip.changed" => Some("Changed a site's IP address"),
        "account.ip_blocker.added" => Some("Blocked addresses for the account websites"),
        "account.ip_blocker.post" => Some("Changed the addresses blocked for the account websites"),
        "account.ip_blocker.removed" => Some("Removed a blocked address"),
        "account.ipv6.assigned" => Some("Assigned an IPv6 address to an account"),
        "account.leech_protection.removed" => Some("Removed a login limit from a protected folder"),
        "account.leech_protection.saved" => Some("Saved a login limit for a protected folder"),
        "account.leech_protection.triggered" => {
            Some("A protected folder user passed the login limit")
        }
        "account.limits.configuration_failed" => Some("Account limit change failed on the host"),
        "account.limits.updated" => Some("Changed the limits of an account"),
        "account.logs.settings.updated" => Some("Saved raw access log archive settings"),
        "account.mailx.apply" => Some("Applied the mail policy of a domain"),
        "account.mailx.archive.put" => Some("Changed the mail archive of a domain"),
        "account.mailx.domains.put" => Some("Changed the mail settings of a domain"),
        "account.mailx.greylisting.put" => Some("Changed greylisting for a domain"),
        "account.mailx.routing.put" => Some("Changed mail routing for a domain"),
        "account.owner_changed" => Some("Changed an account owner"),
        "account.packages.reinstall" => Some("Reinstalled a PEAR package"),
        "account.packages.update" => Some("Updated a PEAR package"),
        "account.password.changed" => Some("Changed an account password"),
        "account.password_change.cleared" => Some("Cleared a required password change"),
        "account.password_change.forced" => Some("Required a password change"),
        "account.perl-modules.install" => Some("Installed a Perl module"),
        "account.perl-modules.reinstall" => Some("Reinstalled a Perl module"),
        "account.perl-modules.uninstall" => Some("Removed a Perl module"),
        "account.perl_modules" => Some("Changed the Perl modules of an account"),
        "account.pg.databases.create" => Some("Created a database"),
        "account.pg.databases.delete" => Some("Purged a database"),
        "account.pg.databases.restore" => Some("Restored a database"),
        "account.pg.databases.trash" => Some("Moved a database to trash"),
        "account.pg.users.create" => Some("Created a «PostgreSQL» user"),
        "account.pg.users.delete" => Some("Deleted a database user"),
        "account.pg.users.password" => Some("Changed a database user password"),
        "account.pgp.delete" => Some("Removed account OpenPGP keys"),
        "account.pgp.generate" => Some("Generated account OpenPGP keys"),
        "account.pgp.import" => Some("Imported account OpenPGP keys"),
        "account.php.ini.updated" => Some("Updated domain PHP INI overrides"),
        "account.php_ini.apply" => Some("Changed the PHP settings of a site"),
        "account.php_slow_log.set" => Some("Changed the slow log limit of a site"),
        "account.plan_changed" => Some("Changed an account plan"),
        "account.preferences.update" => Some("Changed the account preferences"),
        "account.provision.host_recovery_attested" => {
            Some("Attested recovery of an interrupted account provisioning")
        }
        "account.provisioned" => Some("Provisioned an account"),
        "account.proxy_project.created" => Some("Created a standalone proxy project"),
        "account.proxy_project.deleted" => Some("Deleted a standalone proxy project"),
        "account.proxy_project.rule_added" => Some("Added a proxy project routing rule"),
        "account.proxy_project.rule_removed" => Some("Removed a proxy project routing rule"),
        "account.proxy_project.updated" => Some("Updated a standalone proxy project"),
        "account.proxy_projects.create" => Some("Created a proxy project"),
        "account.proxy_projects.delete" => Some("Deleted a proxy project"),
        "account.proxy_projects.put" => Some("Changed a proxy project"),
        "account.proxy_projects.rules.add" => Some("Added a rule to a proxy project"),
        "account.proxy_projects.rules.delete" => Some("Deleted a rule of a proxy project"),
        "account.proxy_rule.added" => Some("Added a path-scoped site proxy rule"),
        "account.proxy_rule.removed" => Some("Removed a path-scoped site proxy rule"),
        "account.proxy_rule.updated" => Some("Updated a path-scoped site proxy rule"),
        "account.proxy_rules.create" => Some("Created a site proxy rule"),
        "account.proxy_rules.delete" => Some("Deleted a site proxy rule"),
        "account.proxy_rules.put" => Some("Changed a site proxy rule"),
        "account.rearrange.recovered" => Some("Settled an interrupted account move"),
        "account.rearrange.started" => Some("Started moving an account to another home"),
        "account.rename.started" => Some("Started changing an account's user name"),
        "account.rename.undone" => Some("Started giving an account its earlier user name back"),
        "account.renamed" => Some("Changed an account's user name"),
        "account.runtime.app.deps" => Some("Started installing the dependencies of an application"),
        "account.runtime.app.remove" => Some("Removed an application"),
        "account.runtime.app.restart" => Some("Restarted an application"),
        "account.runtime.app.save" => Some("Saved an application"),
        "account.runtime.app.start" => Some("Started an application"),
        "account.runtime.app.stop" => Some("Stopped an application"),
        "account.runtime.cache.flush" => Some("Emptied a cache of an account"),
        "account.runtime.cache.save" => Some("Changed a cache of an account"),
        "account.runtime.compression.save" => Some("Changed site compression"),
        "account.runtime.container.prune" => Some("Removed unused container images"),
        "account.runtime.container.remove" => Some("Removed a container"),
        "account.runtime.container.restart" => Some("Restarted a container"),
        "account.runtime.container.run" => Some("Created a container"),
        "account.runtime.container.start" => Some("Started a container"),
        "account.runtime.container.stop" => Some("Stopped a container"),
        "account.runtime.project.save" => Some("Saved a Go or Java project"),
        "account.runtime.pyenv.create" => Some("Created a Python environment"),
        "account.runtime.pyenv.remove" => Some("Removed a Python environment"),
        "account.runtime.webapp.configure" => Some("Configured a web app"),
        "account.runtime.webapp.deploy" => Some("Deployed a web app"),
        "account.runtime.webapp.mode" => Some("Changed a web app run mode"),
        "account.runtime.webapp.redeploy" => Some("Redeployed a web app"),
        "account.runtime.webapp.stage" => Some("Staged a web app"),
        "account.runtime.worker.remove" => Some("Removed a worker"),
        "account.runtime.worker.restart" => Some("Restarted a worker"),
        "account.runtime.worker.save" => Some("Saved a worker"),
        "account.runtime.worker.start" => Some("Started a worker"),
        "account.runtime.worker.stop" => Some("Stopped a worker"),
        "account.skeleton.copied" => Some("Copied the skeleton into a new account"),
        "account.suspend.configuration_failed" => Some("Account suspension failed on the host"),
        "account.site-copy" => Some("Copied a site"),
        "account.suspended" => Some("Suspended an account"),
        "account.terminated" => Some("Terminated an account"),
        "account.unsuspend.configuration_failed" => Some("Account unsuspension failed on the host"),
        "account.unsuspended" => Some("Unsuspended an account"),
        "account.update.configuration_failed" => Some("Account update failed on the host"),
        "account.waf.put" => Some("Changed the web application firewall of a site"),
        "account.web_stats.metrics_saved" => Some("Updated the web statistics engines of a site"),
        "account.website-backup.create" => Some("Backed up a website"),
        "account.website-backup.extract" => Some("Extracted a website backup"),
        "account.website-backup.recover" => Some("Put back what a restore replaced"),
        "account.website-backup.restore" => Some("Restored a website backup"),
        "accounts.admin.password_change" => Some("Changed own administrator password"),
        "accounts.bandwidth.relief" => {
            Some("Relieved an account from its bandwidth limit until 00:00 UTC")
        }
        "accounts.bandwidth.reset" => Some("Reset a custom bandwidth limit to the package value"),
        "accounts.create" => Some("Created a hosting account"),
        "accounts.delete" => Some("Terminated an account"),
        "accounts.enhancements.set" => Some("Changed the add-on features of an account"),
        "accounts.ip" => Some("Changed a site's IP address"),
        "accounts.ipv6" => Some("Assigned an IPv6 address to an account"),
        "accounts.limits" => Some("Changed the custom limits of an account"),
        "accounts.owner" => Some("Changed the owner of an account"),
        "accounts.password" => Some("Changed an account password"),
        "accounts.repair_submitted" => Some("Started an account repair"),
        "accounts.restore" => Some("Restored an account from the trash"),
        "accounts.skeleton.delete" => Some("Deleted a skeleton file"),
        "accounts.skeleton.put" => Some("Saved a skeleton file"),
        "accounts.suspend" => Some("Suspended an account"),
        "accounts.trash" => Some("Moved an account to the trash"),
        "accounts.trash.delete" => Some("Deleted an account in the trash permanently"),
        "accounts.unsuspend" => Some("Unsuspended an account"),
        "accounts.update" => Some("Updated an account"),
        "accounts.web_templates.delete" => Some("Deleted a web template"),
        "accounts.web_templates.put" => Some("Saved a web template"),
        "admin.preferences.updated" => Some("Updated own display preferences"),
        "admin_favorites.put" => Some("Changed own pinned pages"),
        "admin_notifications.read" => Some("Marked notifications as read"),
        "admin_preferences.put" => Some("Updated own display preferences"),
        "agent.access_denied" => Some("Denied agent access"),
        "agent.internal_error" => Some("Recorded an agent error"),
        "agent.peer_denied" => Some("Agent refused a request from an unauthorized local user"),
        "alerting.browser_added" => Some("Added a browser to an alert channel"),
        "alerting.browser_removed" => Some("Removed a browser from an alert channel"),
        "alerting.channel_created" => Some("Added an alert channel"),
        "alerting.channel_tested" => Some("Tested an alert channel"),
        "alerting.channel_updated" => Some("Changed an alert channel"),
        "announcements.dismiss" => Some("Dismissed an announcement"),
        "api.call" => Some("Called the API with a token"),
        "api.internal_error" => Some("Recorded an internal error"),
        "api.token_call" => Some("Authenticated an API token request"),
        "app.installed" => Some("Installed an application"),
        "app.staging.cloned" => Some("Cloned a staging site"),
        "app.staging.pushed" => Some("Pushed a staging site"),
        "audit.exported" => Some("Exported the audit log"),
        "auth.2fa_disabled" => Some("Disabled two-factor authentication"),
        "auth.2fa_enabled" => Some("Enabled two-factor authentication"),
        "auth.api_token.created" => Some("Created an API token"),
        "auth.api_token.revoked" => Some("Revoked an API token"),
        "auth.csrf_rejected" => Some("Rejected a forged request"),
        "auth.external_failed" => Some("Refused an external sign-in"),
        "auth.external_identity_linked" => Some("Linked an external identity"),
        "auth.external_identity_unlinked" => Some("Unlinked an external identity"),
        "auth.external_not_linked" => Some("Refused an unlinked external identity"),
        "auth.external_verified" => Some("Verified an external sign-in"),
        "auth.identity_authority_restored" => Some("Restored the identity authority"),
        "auth.lockout" => Some("Locked sign-in"),
        "auth.login" => Some("audit-labels\u{0004}Signed in"),
        "auth.login_denied_address" => Some("Refused a sign-in from a denied address"),
        "auth.login_denied_suspended" => Some("Refused a suspended sign-in"),
        "auth.login_failed" => Some("Failed sign-in"),
        "auth.login_locked" => Some("Refused a locked sign-in"),
        "auth.logout" => Some("audit-labels\u{0004}Signed out"),
        "auth.mfa_seal_key_loss_recovered" => Some("Recovered a lost two-factor seal"),
        "auth.mfa_seal_key_rotated" => Some("Rotated the two-factor seal key"),
        "auth.origin_rejected" => Some("Rejected the request origin"),
        "auth.passkey_added" => Some("Added a passkey"),
        "auth.passkey_removed" => Some("Removed a passkey"),
        "auth.password_changed" => Some("Changed a password"),
        "auth.password_reset" => Some("Reset a password"),
        "auth.personal-preferences.updated" => Some("Changed personal preferences"),
        "auth.reauthentication_failed" => Some("Failed password confirmation"),
        "auth.root_initialized" => Some("Initialized the root account"),
        "auth.security_questions_answered" => Some("Answered the security questions"),
        "auth.security_questions_failed" => Some("Gave wrong security answers"),
        "auth.security_questions_updated" => Some("Updated the security questions"),
        "auth.session_revoked" => Some("Revoked a session"),
        "auth.sessions_revoked_others" => Some("Revoked other sessions"),
        "auth.verified_address_added" => Some("Added a verified address"),
        "auth.verified_address_removed" => Some("Removed a verified address"),
        "backup.account.completed" => Some("Finished an account backup"),
        "backup.destination.activate" => Some("Activated a verified backup destination"),
        "backup.destination.created" => Some("Created a backup destination"),
        "backup.destination.revoke" => Some("Revoked backup destination activation"),
        "backup.destination.test" => Some("Tested a backup destination"),
        "backup.removed.given_back" => Some("Gave an account the archives of a removed one"),
        "backup.schedule.updated" => Some("Updated a backup schedule"),
        "backup.snapshot.created" => Some("Created a backup snapshot"),
        "backups.archive.downloaded" => Some("Downloaded an encrypted archive"),
        "backups.archive.fetched" => Some("Fetched an archive from a backup destination"),
        "backups.archive.opened" => Some("Opened an archive file on the server"),
        "backups.destinations.create" => Some("Created a backup destination"),
        "backups.destinations.delete" => Some("Deleted a backup destination"),
        "backups.local.completed" => Some("Finished a local backup"),
        "backups.retention.applied" => Some("Removed backups past their retention"),
        "backups.schedule.put" => Some("Updated a backup schedule"),
        "backups.workspace.dispatch" => Some("Changed the backup settings"),
        "billing.provision.change_package" => Some("The billing system changed an account package"),
        "billing.provision.change_password" => {
            Some("The billing system changed an account password")
        }
        "billing.provision.create" => Some("The billing system created an account"),
        "billing.provision.list" => Some("The billing system read the list of accounts"),
        "billing.provision.packages" => Some("The billing system read the hosting plans"),
        "billing.provision.refused" => Some("Refused a call of the billing system"),
        "billing.provision.sign_in" => Some("The billing system opened an account for its owner"),
        "billing.provision.suspend" => Some("The billing system suspended an account"),
        "billing.provision.terminate" => Some("The billing system terminated an account"),
        "billing.provision.test" => Some("The billing system tested the connection"),
        "billing.provision.unsuspend" => Some("The billing system unsuspended an account"),
        "certificate.candidate_written" => Some("Saved a certificate candidate"),
        "certificate.issued" => Some("Issued a certificate"),
        "certificate_workspace.delete" => Some("Deleted a certificate"),
        "certificates.delete" => Some("Deleted a certificate"),
        "certificates.install" => Some("Installed a certificate"),
        "certificates.requested" => Some("Requested a certificate"),
        "cli.reindex" => Some("Rebuilt the index"),
        "cluster.config.applied" => Some("Applied configuration pushed by the master"),
        "cluster.config.rolled_back" => Some("Rolled back configuration pushed by the master"),
        "cluster.members.saved" => Some("Saved the configuration cluster members"),
        "cluster.node.added" => Some("Added a cluster node"),
        "cluster.push.applied" => Some("Pushed configuration to a member"),
        "cluster.push.failed" => Some("Failed to push configuration to a member"),
        "cluster.push.rolled_back" => Some("Rolled back configuration on a member"),
        "cluster.push.started" => Some("Started a configuration push"),
        "cluster.version.created" => Some("Created a configuration version"),
        "composer.dependencies.requested" => Some("Requested a Composer run"),
        "configuration.health.repair.requested" => Some("Requested a managed configuration repair"),
        "configuration.health.repair.verified" => Some("Verified a managed configuration repair"),
        "cpanel.import.completed" => Some("Finished a «cPanel» import"),
        "cron.create" => Some("Created a cron job"),
        "cron.delete" => Some("Deleted a cron job"),
        "cron.host_run_requested" => Some("Requested a cron job run"),
        "cron.mailto.put" => Some("Updated the cron notification address"),
        "cron.update" => Some("Changed a cron job"),
        "database.created" => Some("Created a database"),
        "database.exported" => Some("Exported a database"),
        "database.imported" => Some("Imported a database dump"),
        "database.maintenance.check" => Some("Checked a database"),
        "database.maintenance.optimize" => Some("Optimized a database"),
        "database.maintenance.repair" => Some("Repaired a database"),
        "database.phpmyadmin.sign_on" => Some("Opened phpMyAdmin"),
        "database.phpmyadmin.sign_on_failed" => Some("Opening phpMyAdmin failed"),
        "database.phppgadmin.sign_on" => Some("Opened phpPgAdmin"),
        "database.phppgadmin.sign_on_failed" => Some("Opening phpPgAdmin failed"),
        "database.postgresql.created" => Some("Created a «PostgreSQL» database"),
        "database.postgresql.purged" => Some("Purged a database"),
        "database.postgresql.restored" => Some("Restored a database"),
        "database.postgresql.trashed" => Some("Moved a database to trash"),
        "database.purged" => Some("Purged a database"),
        "database.quota.locked" => Some("Blocked writes to a database over its limit"),
        "database.quota.unlocked" => Some("Restored writes to a database under its limit"),
        "database.remote_access.add" => Some("Added a remote database host"),
        "database.remote_access.edit" => Some("Edited a remote database host"),
        "database.remote_access.remove" => Some("Removed a remote database host"),
        "database.remote_hosts.updated" => Some("Updated remote database hosts"),
        "database.renamed" => Some("Renamed a database"),
        "database.restored" => Some("Restored a database"),
        "database.trashed" => Some("Moved a database to trash"),
        "database_user.created" => Some("Created a database user"),
        "database_user.deleted" => Some("Deleted a database user"),
        "database_user.password_changed" => Some("Changed a database user password"),
        "database_user.postgresql.created" => Some("Created a «PostgreSQL» user"),
        "database_user.postgresql.deleted" => Some("Deleted a database user"),
        "database_user.postgresql.password_changed" => Some("Changed a password"),
        "database_users.create" => Some("Created a database user"),
        "database_users.delete" => Some("Deleted a database user"),
        "database_users.grant" => Some("Changed the privileges of a database user"),
        "database_users.password" => Some("Changed a database user password"),
        "databases.applied" => Some("Gave MariaDB the databases that waited for it"),
        "databases.create" => Some("Created a database"),
        "databases.purge" => Some("Purged a database"),
        "databases.remote_hosts.put" => Some("Updated remote database hosts"),
        "databases.rename" => Some("Renamed a database"),
        "databases.restore" => Some("Restored a database"),
        "databases.trash" => Some("Moved a database to trash"),
        "developer.explorer.read" => Some("Read an approved API operation"),
        "developer.shell.call" => Some("Ran an API shell call"),
        "dns.cleanup" => Some("Cleaned «DNS» records"),
        "dns.cluster.copy_refused" => Some("A zone copy from a cluster member was refused"),
        "dns.cluster.copy_removed" => Some("A cluster member removed a zone copy"),
        "dns.cluster.copy_written" => Some("A cluster member wrote a zone copy"),
        "dns.cluster.member_disabled" => {
            Some("A DNS cluster member was disabled after repeated failures")
        }
        "dns.cluster.updated" => Some("Updated the «DNS» cluster"),
        "dns.dnssec.add_key" => Some("Added a DNSSEC key"),
        "dns.dnssec.disable" => Some("Turned off DNSSEC for a zone"),
        "dns.dnssec.enable" => Some("Turned on DNSSEC for a zone"),
        "dns.dnssec.key_activate" => Some("Activated a DNSSEC key"),
        "dns.dnssec.key_deactivate" => Some("Deactivated a DNSSEC key"),
        "dns.dnssec.key_publish" => Some("Published a DNSSEC key"),
        "dns.dnssec.key_remove" => Some("Removed a DNSSEC key"),
        "dns.dnssec.key_unpublish" => Some("Unpublished a DNSSEC key"),
        "dns.dnssec.nsec" => Some("Changed the DNSSEC denial of existence"),
        "dns.dnssec.post" => Some("Changed DNSSEC for a zone"),
        "dns.dnssec.rollover_finish" => Some("Finished a DNSSEC key rollover"),
        "dns.dnssec.rollover_start" => Some("Started a DNSSEC key rollover"),
        "dns.dynamic.created" => Some("Created a Dynamic DNS credential"),
        "dns.dynamic.deleted" => Some("Removed a Dynamic DNS credential"),
        "dns.dynamic.rotated" => Some("Rotated a Dynamic DNS credential"),
        "dns.dynamic.updated" => Some("Updated a Dynamic DNS record"),
        "dns.email_auth.batch" => Some("Provisioned email authentication"),
        "dns.email_auth.batch_provisioned" => Some("Provisioned email authentication"),
        "dns.template.applied" => Some("Applied a «DNS» template"),
        "dns.templates.apply" => Some("Applied a DNS zone template"),
        "dns.templates.put" => Some("Saved a DNS zone template"),
        "dns.tools.check_submitted" => Some("Queued «DNS» zone checks"),
        "dns.zone.deleted" => Some("Deleted a «DNS» zone"),
        "dns.zone.saved" => Some("Saved a «DNS» zone"),
        "dns.mail_provider.apply" => Some("Set up a mail provider in a DNS zone"),
        "dns.zones.delete" => Some("Deleted a DNS zone"),
        "dns.zones.put" => Some("Saved a DNS zone"),
        "domain.created" => Some("Created a domain"),
        "domain.custom_config.deleted" => Some("Deleted domain configuration"),
        "domain.custom_config.rollback" => Some("Rolled back domain configuration"),
        "domain.custom_config.updated" => Some("Updated domain configuration"),
        "domain.deleted" => Some("Deleted a domain"),
        "domain.site_publisher.publish" => Some("Published a site template"),
        "domain.site_publisher.rollback" => Some("Restored previous site index files"),
        "domain.site_started" => Some("Started a site"),
        "domain.site_stopped" => Some("Stopped a site"),
        "domain.updated" => Some("Updated a domain"),
        "domains.create" => Some("Created a domain"),
        "domains.custom_config.delete" => Some("Deleted domain configuration"),
        "domains.custom_config.put" => Some("Updated domain configuration"),
        "domains.delete" => Some("Deleted a domain"),
        "domains.force_https" => Some("Updated Force HTTPS redirect for a domain"),
        "domains.htaccess.php_migrated" => Some("Moved PHP settings out of an .htaccess file"),
        "domains.htaccess.restored" => Some("Restored an .htaccess file"),
        "domains.htaccess.saved" => Some("Saved an .htaccess file"),
        "domains.reverse_proxy.put" => Some("Changed the reverse proxy of a domain"),
        "domains.site_settings.put" => Some("Changed the site settings of a domain"),
        "domains.update" => Some("Updated a domain"),
        "domains.web_directives.saved" => Some("Saved the web directives of a domain"),
        "dynamic_dns.create" => Some("Created a Dynamic DNS credential"),
        "dynamic_dns.delete" => Some("Removed a Dynamic DNS credential"),
        "dynamic_dns.rotate" => Some("Rotated a Dynamic DNS credential"),
        "email.disk_usage.cleanup" => Some("Deleted messages with Email Disk Usage"),
        "feature_list.created" => Some("Created a feature list"),
        "feature_lists.create" => Some("Created a feature list"),
        "feature_lists.delete" => Some("Deleted a feature list"),
        "feature_lists.update" => Some("Changed a feature list"),
        "file.chmod" => Some("Changed file permissions"),
        "file.compress" => Some("Compressed a file or folder"),
        "file.copy" => Some("Copied a file"),
        "file.empty_trash" => Some("Emptied the trash"),
        "file.extract" => Some("Extracted an archive"),
        "file.mkdir" => Some("Created a directory"),
        "file.move" => Some("Moved or renamed a file"),
        "file.purge_trash" => Some("Permanently deleted a trashed file"),
        "file.restore" => Some("Restored a file"),
        "file.trash" => Some("Moved a file to trash"),
        "file.write" => Some("Wrote a file"),
        "file_share.link_created" => Some("Created a file share link"),
        "file_share.link_revoked" => Some("Revoked a file share link"),
        "file_share.link_used" => Some("Downloaded a file through a share link"),
        "firewall.address.blocked" => Some("Blocked addresses for a while"),
        "firewall.address.unblocked" => Some("Let blocked addresses in again"),
        "firewall.attack.ended" => Some("Ended the attack mode"),
        "firewall.attack.started" => Some("Started the attack mode"),
        "firewall.change.confirmed" => Some("Kept a firewall change"),
        "firewall.change.reverted" => Some("Reverted a firewall change"),
        "firewall.change.superseded" => Some("Replaced a firewall change with a newer one"),
        "firewall.countries.updated" => Some("Changed the countries the firewall refuses"),
        "firewall.doors.updated" => Some("Changed who reaches a service"),
        "firewall.flood.requested" => Some("Requested a flood protection change"),
        "firewall.imported" => Some("Imported firewall rules"),
        "firewall.policy.updated" => Some("Changed the firewall switch or ping response"),
        "firewall.prefix_list.deleted" => Some("Deleted a firewall address list"),
        "firewall.prefix_list.replaced" => Some("Replaced a firewall address list"),
        "firewall.rule.created" => Some("Created a firewall rule"),
        "firewall.rule.deleted" => Some("Deleted a firewall rule"),
        "firewall.rule.moved" => Some("Moved a firewall rule"),
        "firewall.rule.updated" => Some("Updated a firewall rule"),
        "firewall.rules.ordered" => Some("Changed the order of the firewall rules"),
        "firewall.staged.applied" => Some("Applied staged firewall changes"),
        "firewall.staged.discarded" => Some("Discarded staged firewall changes"),
        "firewall.staged.updated" => Some("Staged a firewall change"),
        "firewall.trusted.updated" => Some("Changed the trusted addresses of the firewall"),
        "ftp.anonymous.put" => Some("Changed Anonymous FTP"),
        "ftp.anonymous.updated" => Some("Changed Anonymous FTP"),
        "ftp.session.disconnected" => Some("Disconnected FTP sessions"),
        "generation.restore_requested" => Some("Requested a configuration restore"),
        "git.repo.created" => Some("Created a «Git» repository"),
        "git.repo.deployed" => Some("Deployed a «Git» repository"),
        "handoff.consumed" => Some("Opened a panel with a one-time sign-in"),
        "handoff.issued" => Some("Issued a one-time panel sign-in"),
        "handoff.refused" => Some("Refused a one-time panel sign-in"),
        "host.databases.check" => Some("Checked database tables"),
        "host.databases.check_requested" => Some("Requested a database table check"),
        "host.databases.postgresql_password" => Some("Changed the «PostgreSQL» superuser password"),
        "host.databases.postgresql_password_requested" => {
            Some("Requested a «PostgreSQL» superuser password change")
        }
        "host.databases.repair" => Some("Repaired database tables"),
        "host.databases.repair_requested" => Some("Requested a database table repair"),
        "host.databases.root_password" => Some("Changed the «MariaDB» root password"),
        "host.databases.root_password_requested" => {
            Some("Requested a «MariaDB» root password change")
        }
        "host.db_profiles.activated" => Some("Activated a database server profile"),
        "host.db_profiles.deleted" => Some("Deleted a database server profile"),
        "host.db_profiles.saved" => Some("Saved a database server profile"),
        "host.process.kill_user" => Some("Host killed all processes of an account"),
        "host.process.kill_user_requested" => {
            Some("Host received a request to kill all processes of an account")
        }
        "host.process.signal" => Some("Host signalled a process"),
        "host.process.signal_requested" => Some("Host received a process signal request"),
        "host.workspace.addon_service_config_applied" => {
            Some("Applied add-on service drop-in configuration")
        }
        "host.workspace.database_charset_applied" => {
            Some("Applied database character set and collation")
        }
        "host.workspace.php_ini_applied" => Some("Applied global server PHP INI overrides"),
        "ip.deleted" => Some("Deleted an address"),
        "ip.migrated" => Some("Migrated server addresses"),
        "ip.pool.rebuilt" => Some("Rebuilt the IP address pool"),
        "ip.ranges.saved" => Some("Saved IPv6 ranges"),
        "ip.saved" => Some("Saved an address"),
        "ip.sites_changed" => Some("Changed several sites' IP addresses"),
        "ip.updated" => Some("Updated an address"),
        "ips.change_many" => Some("Changed the IP address of several accounts"),
        "ips.delete" => Some("Removed a server IP address"),
        "ips.migrate" => Some("Migrated server addresses"),
        "ips.pool_rebuilt" => Some("Rebuilt the IP address pool"),
        "ips.primary_set" => Some("Changed the primary IP address"),
        "ips.ranges.put" => Some("Saved IPv6 ranges"),
        "ips.save" => Some("Saved the server IP addresses"),
        "ips.update" => Some("Changed a server IP address"),
        "lifecycle.cpanel_import" => Some("Imported from «cPanel»"),
        "lifecycle.transfer" => Some("Started a transfer"),
        "logs.settings.put" => Some("Saved raw access log archive settings"),
        "mail_access.password_add" => Some("Created a device password"),
        "mail_access.password_remove" => Some("Removed a device password"),
        "mail_access.passwords_only" => Some("Changed which passwords mail programs may use"),
        "mail_access.share_remove" => Some("Ended a mailbox share"),
        "mail_pull.checked" => Some("Looked into a mailbox on another server"),
        "mail_pull.started" => Some("Started a mail import from another server"),
        "mail_pull.stopped" => Some("Stopped a mail import"),
        "mail_access.share_save" => Some("Shared a mailbox"),
        "mail.archive.retention" => Some("Changed the mail archive retention"),
        "mail.reports.read" => Some("Read the reports of other mail servers"),
        "mail.autoresponder.deleted" => Some("Deleted an autoresponder"),
        "mail.autoresponder.updated" => Some("Saved an autoresponder"),
        "mail.autoresponders.delete" => Some("Deleted an autoresponder"),
        "mail.autoresponders.put" => Some("Saved an autoresponder"),
        "mail.boxtrapper.lists_saved" => Some("Saved the BoxTrapper sender lists"),
        "mail.boxtrapper.queue_action" => Some("Acted on the BoxTrapper queue"),
        "mail.boxtrapper.updated" => Some("Updated BoxTrapper settings"),
        "mail.caldav_carddav.updated" => Some("Updated calendar and contacts"),
        "mail.default_address.updated" => Some("Updated a default address"),
        "mail.default_addresses.put" => Some("Updated a default address"),
        "mail.delivery_report.logged" => Some("Logged a delivery report"),
        "mail.domain_forwarder.created" => Some("Created a domain forwarder"),
        "mail.domain_forwarder.deleted" => Some("Deleted a domain forwarder"),
        "mail.domain_forwarders.create" => Some("Created a domain forwarder"),
        "mail.domain_forwarders.delete" => Some("Deleted a domain forwarder"),
        "mail.filter.created" => Some("Created a mail filter"),
        "mail.filter.deleted" => Some("Deleted a mail filter"),
        "mail.filters.create" => Some("Created a mail filter"),
        "mail.filters.delete" => Some("Deleted a mail filter"),
        "mail.filters.reorder" => Some("Reordered the mail filters"),
        "mail.filters.update" => Some("Changed a mail filter"),
        "mail.forwarder.created" => Some("Created a forwarder"),
        "mail.forwarder.deleted" => Some("Deleted a forwarder"),
        "mail.forwarders.create" => Some("Created a forwarder"),
        "mail.forwarders.delete" => Some("Deleted a forwarder"),
        "mail.greylisting.saved" => Some("Saved greylisting domains"),
        "mail.import_csv" => Some("Imported mail from a «CSV»"),
        "mail.ips.put" => Some("Updated mail addresses"),
        "mail.ips.updated" => Some("Updated mail addresses"),
        "mail.mailing_list.created" => Some("Created a mailing list"),
        "mail.mailing_list.deleted" => Some("Deleted a mailing list"),
        "mail.mailing_list.moderated" => Some("Decided held mailing list messages"),
        "mail.mailing_list.password_changed" => {
            Some("Changed a mailing list administrator password")
        }
        "mail.mailing_list.password_reset" => Some("Reset a mailing list administrator password"),
        "mail.mailing_list.policy_saved" => Some("Saved a mailing list posting policy"),
        "mail.mailing_lists.create" => Some("Created a mailing list"),
        "mail.mailing_lists.delete" => Some("Deleted a mailing list"),
        "mail.mailing_lists.moderation.put" => Some("Changed the moderation of a mailing list"),
        "mail.mailing_lists.password" => Some("Changed a mailing list administrator password"),
        "mail.mailing_lists.restarted" => Some("Restarted mailing list delivery"),
        "mail.maintenance.job" => Some("Started a mail maintenance job"),
        "mail.maintenance.repair_submitted" => Some("Queued a mailbox permission repair"),
        "mail.marketing.campaigns_pause" => Some("Paused a mail campaign"),
        "mail.marketing.campaigns_remove" => Some("Removed a mail campaign"),
        "mail.marketing.campaigns_save" => Some("Saved a mail campaign"),
        "mail.marketing.campaigns_start" => Some("Started a mail campaign"),
        "mail.marketing.campaigns_test" => Some("Sent a test campaign message"),
        "mail.marketing.flows_duplicate" => Some("Duplicated a mail flow"),
        "mail.marketing.flows_remove" => Some("Removed a mail flow"),
        "mail.marketing.flows_save" => Some("Saved a mail flow"),
        "mail.marketing.flows_toggle" => Some("Turned a mail flow on or off"),
        "mail.marketing.groups_add" => Some("Added a subscriber group"),
        "mail.marketing.groups_remove" => Some("Removed a subscriber group"),
        "mail.marketing.subscribers_import" => Some("Imported subscribers"),
        "mail.marketing.subscribers_move" => Some("Moved a subscriber"),
        "mail.marketing.subscribers_remove" => Some("Removed a subscriber"),
        "mail.marketing.subscribers_status" => Some("Changed a subscriber status"),
        "mail.marketing.suppressed_add" => Some("Added a suppressed address"),
        "mail.marketing.suppressed_remove" => Some("Removed a suppressed address"),
        "mail.marketing.suppressed_scan" => Some("Scanned subscribers for invalid domains"),
        "mail.marketing.templates_duplicate" => Some("Duplicated a mail template"),
        "mail.marketing.templates_remove" => Some("Removed a mail template"),
        "mail.marketing.templates_save" => Some("Saved a mail template"),
        "mail.outbound.deleted" => Some("Deleted held outgoing mail"),
        "mail.outbound.held" => Some("Held outgoing mail"),
        "mail.outbound.released" => Some("Released held outgoing mail"),
        "mail.quarantine.agent.change_requested" => Some("Requested a quarantine change"),
        "mail.queue.held_delete" => Some("Deleted held messages"),
        "mail.queue.held_release" => Some("Released held messages"),
        "mail.routing.rolled_back" => Some("Restored mail routing after a failed apply"),
        "mail.routing.saved" => Some("Saved email routing"),
        "mail.spam.learn" => Some("Trained the spam filter"),
        "mail.spam_settings.put" => Some("Updated spam settings"),
        "mail.spam_settings.updated" => Some("Updated spam settings"),
        "mail.vacation.put" => Some("Updated a vacation reply"),
        "mailbox.deleted" => Some("Deleted a mailbox"),
        "monitoring.process_killer.run" => Some("Ran the background process killer on the host"),
        "ops.accepted" => Some("Started a server assistant action"),
        "ops.acknowledged" => Some("Acknowledged a server assistant finding"),
        "ops.completed" => Some("Completed a server assistant action"),
        "ops.policy" => Some("Changed a server assistant rule"),
        "ops.queued" => Some("Queued a server assistant action for review"),
        "ops.rejected" => Some("Rejected a server assistant action"),
        "ops.rolled-back" => Some("Rolled back a server assistant action"),
        "ops.unavailable" => Some("A server assistant check could not run"),
        "ops.unconfirmed" => Some("A server assistant action has no confirmed outcome"),
        "ops.verify" => Some("Ran a server assistant action that needs a check"),
        "panel.backups.created" => Some("Created a panel snapshot"),
        "panel.backups.deleted" => Some("Deleted a panel snapshot"),
        "panel.backups.restored" => Some("Restored a panel snapshot"),
        "panel.backups.uploaded" => Some("Uploaded a panel snapshot"),
        "panel.branding.asset_delete" => Some("Removed a branding image"),
        "panel.branding.asset_put" => Some("Uploaded a branding image"),
        "panel.branding.delete" => Some("Reset the branding"),
        "panel.branding.favicon_removed" => Some("Removed the favicon"),
        "panel.branding.favicon_uploaded" => Some("Uploaded the favicon"),
        "panel.branding.logo_removed" => Some("Removed the panel logo"),
        "panel.branding.logo_uploaded" => Some("Uploaded the panel logo"),
        "panel.branding.put" => Some("Updated branding"),
        "panel.branding.updated" => Some("Updated branding"),
        "panel.languages.catalog_delete" => Some("Removed an uploaded translation catalog"),
        "panel.languages.catalog_removed" => Some("Removed an uploaded translation catalog"),
        "panel.languages.catalog_upload" => Some("Uploaded a translation catalog"),
        "panel.languages.catalog_uploaded" => Some("Uploaded a translation catalog"),
        "panel.languages.copied" => Some("Copied a locale"),
        "panel.languages.copy_create" => Some("Created a locale copy"),
        "panel.languages.copy_delete" => Some("Deleted a locale copy"),
        "panel.languages.copy_removed" => Some("Deleted a locale copy"),
        "panel.languages.update" => Some("Updated the offered languages"),
        "panel.languages.updated" => Some("Updated the offered languages"),
        "panel.release.fetch" => Some("Started fetching a published release"),
        "panel.release.index" => Some("Read the signed release index"),
        "panel.settings.put" => Some("Updated panel settings"),
        "panel.settings.updated" => Some("Updated panel settings"),
        "panel.upgrade.dispatch" => Some("Sent a panel upgrade to the lifecycle service"),
        "panel.whmcs.put" => Some("Updated billing settings"),
        "panel.whmcs.token" => Some("Created a new billing API token"),
        "panel_access.gate.put" => Some("Saved the panel access rules"),
        "panel_access.put" => Some("Saved the panel access rules"),
        "panel_access.service" => Some("Reloaded or restarted the panel service"),
        "panel_access.temporary.create" => Some("Created a temporary sign-in link"),
        "panel_access.temporary.revoke" => Some("Revoked a temporary sign-in link"),
        "personal_preferences.put" => Some("Changed personal preferences"),
        "plan.created" => Some("Created a plan"),
        "plan.deleted" => Some("Deleted a plan"),
        "plan.updated" => Some("Updated a plan"),
        "plans.create" => Some("Created a plan"),
        "plans.delete" => Some("Deleted a plan"),
        "plans.update" => Some("Updated a plan"),
        "qualification.operation" => Some("Requested an operation in qualification mode"),
        "rbac.denied" => Some("Denied by a role"),
        "reconcile.applied" => Some("Applied a generation"),
        "reconcile.attention_resolved" => Some("Resolved reconciler attention"),
        "reconcile.failed" => Some("Reconcile failed"),
        "reconcile.recovered" => Some("Recovered a generation"),
        "reconcile.rolled_back" => Some("Rolled back a generation"),
        "reseller.acl_list.applied" => Some("Applied a privilege list to resellers"),
        "reseller.acl_list.deleted" => Some("Deleted a reseller privilege list"),
        "reseller.acl_list.saved" => Some("Saved a reseller privilege list"),
        "reseller.created" => Some("Created a reseller"),
        "reseller.deleted" => Some("Deleted a reseller"),
        "reseller.email.sent" => Some("Emailed all resellers"),
        "reseller.suspended" => Some("Suspended a reseller"),
        "reseller.unsuspended" => Some("Unsuspended a reseller"),
        "reseller.updated" => Some("Updated a reseller"),
        "resellers.acl_lists.apply" => Some("Applied a reseller privilege list"),
        "resellers.acl_lists.delete" => Some("Deleted a reseller privilege list"),
        "resellers.acl_lists.put" => Some("Saved a reseller privilege list"),
        "resellers.create" => Some("Created a reseller"),
        "resellers.delete" => Some("Deleted a reseller"),
        "resellers.suspend" => Some("Suspended a reseller"),
        "resellers.unsuspend" => Some("Unsuspended a reseller"),
        "resellers.update" => Some("Updated a reseller"),
        "resellers.web_stats.put" => Some("Updated the statistics engine locks of a reseller"),
        "restore.completed" => Some("Finished a restore"),
        "security.lockout.cleared" => Some("Lifted a sign-in lock"),
        "security.sign_in_policy.updated" => Some("Saved the sign-in policy"),
        "security.ssh.key.change_requested" => Some("Requested an SSH key change"),
        "security.ssh.service" => Some("Started or stopped the SSH service"),
        "server.account_enhancements.put" => Some("Changed the add-on features on offer"),
        "server.account_templates.create" => Some("Created an account template"),
        "server.account_templates.delete" => Some("Deleted an account template"),
        "server.account_templates.update" => Some("Changed an account template"),
        "server.addon_service.config_updated" => {
            Some("Updated add-on service drop-in configuration")
        }
        "server.alerts.updated" => Some("Updated alert rules"),
        "server.announcement.archived" => Some("Archived an announcement"),
        "server.announcement.created" => Some("Published an announcement"),
        "server.announcement.updated" => Some("Updated an announcement"),
        "server.announcements.archive" => Some("Archived an announcement"),
        "server.announcements.create" => Some("Published an announcement"),
        "server.announcements.delete" => Some("Deleted an announcement"),
        "server.announcements.update" => Some("Changed an announcement"),
        "server.app_installer.install_requested" => {
            Some("Requested application installation onto a domain")
        }
        "server.app_installer.job_submitted" => Some("Submitted an application installer host job"),
        "server.app_installer.remove_requested" => {
            Some("Requested removal of an installed application")
        }
        "server.applications.index_imported" => Some("Took a signed application index"),
        "server.applications.put" => Some("Changed the applications accounts can install"),
        "server.backup_recovery.confirmed" => {
            Some("Confirmed that the backup recovery sheet is saved")
        }
        "server.backup_recovery.imported" => Some("Put a backup recovery key on the server"),
        "server.backup_recovery.shown" => Some("Opened the backup recovery sheet"),
        "server.backup_run.failed" => Some("Backup run failed"),
        "server.benchmark.run" => Some("Requested a bounded server benchmark"),
        "server.config_as_code.applied" => Some("Imported configuration files"),
        "server.config_as_code.apply" => Some("Imported configuration files"),
        "server.config_as_code.exported" => Some("Exported the configuration"),
        "server.container.app.install" => Some("Installed a container app"),
        "server.container.catalog_imported" => Some("Updated the container app catalog"),
        "server.container.container.commit" => Some("Saved a container as an image"),
        "server.container.engine.repair" => Some("Repaired container storage"),
        "server.container.image.build" => Some("Built a container image"),
        "server.container.image.export" => Some("Exported a container image"),
        "server.container.image.import" => Some("Imported container images"),
        "server.container.image.prune" => Some("Removed unused container images"),
        "server.container.image.pull" => Some("Pulled a container image"),
        "server.container.image.push" => Some("Pushed a container image"),
        "server.container.image.remove" => Some("Removed a container image"),
        "server.container.network.create" => Some("Created a container network"),
        "server.container.network.prune" => Some("Removed unused container networks"),
        "server.container.network.remove" => Some("Removed a container network"),
        "server.container.policy_saved" => Some("Changed the container trust policy"),
        "server.container.registry.login" => Some("Logged in to a container registry"),
        "server.container.registry.logout" => Some("Logged out of a container registry"),
        "server.container.stack.network" => Some("Changed the networks of a compose stack"),
        "server.container.stack.remove" => Some("Removed a compose stack"),
        "server.container.stack.restart" => Some("Restarted a compose stack"),
        "server.container.stack.restart-policy" => Some("Changed a container restart policy"),
        "server.container.stack.save" => Some("Saved a compose stack"),
        "server.container.stack.start" => Some("Started a compose stack"),
        "server.container.stack.stop" => Some("Stopped a compose stack"),
        "server.container.stack.update" => Some("Updated the images of a compose stack"),
        "server.container.terminal_closed" => Some("Closed a container terminal"),
        "server.container.terminal_opened" => Some("Opened a container terminal"),
        "server.container.volume.create" => Some("Created a container volume"),
        "server.container.volume.prune" => Some("Removed unused container volumes"),
        "server.container.volume.remove" => Some("Removed a container volume"),
        "server.daemon.action" => Some("Started, stopped or restarted a daemon"),
        "server.daemon.created" => Some("Added a supervised daemon"),
        "server.daemon.removed" => Some("Removed a supervised daemon"),
        "server.daemon.updated" => Some("Changed a supervised daemon"),
        "server.daemon_profile.updated" => Some("Changed the supervisor profile"),
        "server.databases.access_hosts.push" => {
            Some("Applied the allowed database hosts to the accounts")
        }
        "server.databases.access_hosts.put" => Some("Changed the allowed database hosts"),
        "server.databases.access_hosts_pushed" => {
            Some("Pushed the additional database access hosts")
        }
        "server.databases.access_hosts_updated" => {
            Some("Saved the additional database access hosts")
        }
        "server.databases.mapped" => Some("Assigned databases to an account"),
        "server.databases.mongodb_auth" => Some("Changed «MongoDB» access control"),
        "server.databases.mongodb_created" => Some("Created a «MongoDB» database"),
        "server.databases.mongodb_deleted" => Some("Deleted «MongoDB» databases"),
        "server.databases.mongodb_imported" => Some("Uploaded a «MongoDB» archive"),
        "server.databases.ownership" => Some("Assigned databases to an account"),
        "server.databases.phpmyadmin_access" => Some("Changed «phpMyAdmin» access"),
        "server.databases.phpmyadmin_access.put" => Some("Changed «phpMyAdmin» access"),
        "server.databases.postgresql.roles" => {
            Some("Synchronized the PostgreSQL users of the accounts")
        }
        "server.databases.postgresql_client_auth" => {
            Some("Edited the «PostgreSQL» client authentication rules")
        }
        "server.databases.postgresql_data_directory" => {
            Some("Moved the «PostgreSQL» data directory")
        }
        "server.databases.postgresql_roles_created" => Some("Created «PostgreSQL» account roles"),
        "server.databases.quota_updated" => Some("Changed a database size limit"),
        "server.databases.redis_flushed" => Some("Cleared a «Redis» database"),
        "server.databases.redis_key_deleted" => Some("Deleted a «Redis» key"),
        "server.databases.redis_key_saved" => Some("Saved a «Redis» key"),
        "server.databases.service_backup" => Some("Backed up a database service"),
        "server.databases.service_backup_deleted" => Some("Deleted a database service backup"),
        "server.databases.service_config" => Some("Edited a database service configuration file"),
        "server.databases.service_control" => Some("Changed the state of a database service"),
        "server.databases.service_password" => Some("Changed a database service password"),
        "server.databases.service_restore" => Some("Restored a database service backup"),
        "server.databases.service_settings" => Some("Changed the settings of a database service"),
        "server.databases.service_version" => Some("Switched the version of a database service"),
        "server.databases.services.mongodb.import" => Some("Imported a MongoDB database"),
        "server.databases.settings.put" => Some("Changed the database settings"),
        "server.databases.settings_updated" => Some("Changed the «MariaDB» server settings"),
        "server.databases.tuning_applied" => Some("Applied «MariaDB» tuning drop-in configuration"),
        "server.databases.tuning_rolled_back" => {
            Some("Rolled back «MariaDB» tuning drop-in configuration")
        }
        "server.databases.use" => Some("Changed the database limits of every account"),
        "server.databases.use.account" => Some("Changed the database limits of one account"),
        "server.ddns.updated" => Some("Changed the dynamic DNS check"),
        "server.ddns_record.created" => Some("Added a dynamic DNS record"),
        "server.ddns_record.removed" => Some("Removed a dynamic DNS record"),
        "server.ddns_record.updated" => Some("Changed a dynamic DNS record"),
        "server.default_index.post" => Some("Updated site index filename ordering"),
        "server.default_index.put" => Some("Updated site index filename ordering"),
        "server.default_index.reset" => Some("Reset site index filename ordering"),
        "server.default_index.updated" => Some("Updated site index filename ordering"),
        "server.default_site.put" => Some("Changed the page shown for unknown sites"),
        "server.demo_mode.put" => Some("Changed the demo mode accounts"),
        "server.demo_mode.updated" => Some("Changed the demo mode accounts"),
        "server.distro_packages.change_requested" => {
            Some("Requested a reviewed distribution package change")
        }
        "server.distro_packages.job_submitted" => Some("Submitted a distribution package host job"),
        "server.dns-cluster.inbound_issued" => Some("Issued a DNS cluster token"),
        "server.dns-cluster.inbound_revoked" => Some("Revoked a DNS cluster token"),
        "server.dns-cluster.member_added" => Some("Added a DNS cluster member"),
        "server.dns-cluster.member_removed" => Some("Removed a DNS cluster member"),
        "server.dns-cluster.member_reset" => Some("Re-enabled a DNS cluster member"),
        "server.dns-cluster.member_updated" => Some("Changed a DNS cluster member"),
        "server.dns-cluster.settings_saved" => Some("Saved the DNS cluster settings"),
        "server.dns-cluster.synced" => Some("Synchronized DNS zones across the cluster"),
        "server.dns_cleanup.done" => Some("Ran the DNS cleanup"),
        "server.dns_cluster.inbound.issue" => Some("Issued a DNS cluster token"),
        "server.dns_cluster.inbound.revoke" => Some("Revoked a DNS cluster token"),
        "server.dns_cluster.member.add" => Some("Added a DNS cluster member"),
        "server.dns_cluster.member.remove" => Some("Removed a DNS cluster member"),
        "server.dns_cluster.member.update" => Some("Changed a DNS cluster member"),
        "server.dns_cluster.put" => Some("Updated the «DNS» cluster"),
        "server.dns_ops.hostname_record" => Some("Added an A record for the hostname"),
        "server.dns_ops.mail_auth" => Some("Started the DKIM and SPF job"),
        "server.dns_tools.ttl_apply" => Some("Changed the TTL of DNS zones"),
        "server.domain_forward.certificate" => Some("Issued the certificate of a domain forward"),
        "server.domain_forward.created" => Some("Added a domain forward"),
        "server.domain_forward.removed" => Some("Removed a domain forward"),
        "server.error_reporting.put" => Some("Changed error reporting"),
        "server.error_reporting.saved" => Some("Changed error reporting"),
        "server.error_reporting.tested" => Some("Sent an error reporting test event"),
        "server.file_sharing.apply" => Some("Applied the file sharing settings"),
        "server.file_sharing.links.create" => Some("Created a file share link"),
        "server.file_sharing.links.revoke" => Some("Revoked a file share link"),
        "server.file_sharing.put" => Some("Changed the file sharing settings"),
        "server.fine_settings.updated" => Some("Updated fine settings"),
        "server.frp.installed" => Some("Installed frp"),
        "server.frp_client.updated" => Some("Changed the frp client"),
        "server.frp_server.updated" => Some("Changed the frp server"),
        "server.frp_tunnel.created" => Some("Added an frp tunnel"),
        "server.frp_tunnel.removed" => Some("Removed an frp tunnel"),
        "server.frp_tunnel.updated" => Some("Changed an frp tunnel"),
        "server.ftp-log.raw_downloaded" => Some("Downloaded a raw FTP log"),
        "server.ftp.settings.put" => Some("Changed the FTP server settings"),
        "server.ftp.settings_updated" => Some("Changed the FTP server settings"),
        "server.hook.called" => Some("A webhook was called"),
        "server.hook.created" => Some("Added a webhook"),
        "server.hook.deleted" => Some("Deleted a hook"),
        "server.hook.ran" => Some("Ran a lifecycle hook"),
        "server.hook.registered" => Some("Registered a hook"),
        "server.hook.removed" => Some("Removed a webhook"),
        "server.hook.reordered" => Some("Changed the hook order"),
        "server.keys_changed" => Some("Changed all panel keys"),
        "server.hook.rotated" => Some("Issued a new webhook key"),
        "server.hook.updated" => Some("Enabled or disabled a hook"),
        "server.hooks.create" => Some("Added a webhook"),
        "server.hooks.delete" => Some("Deleted a hook"),
        "server.hooks.move" => Some("Changed the order of the hooks"),
        "server.hooks.update" => Some("Enabled or disabled a hook"),
        "server.hostname.set" => Some("Changed the hostname"),
        "server.hostname_change" => Some("Changed the hostname"),
        "server.hostname_record.added" => Some("Added an A record for the hostname"),
        "server.hosts_entry.created" => Some("Added a hosts file entry"),
        "server.hosts_entry.removed" => Some("Removed a hosts file entry"),
        "server.hosts_entry.updated" => Some("Changed a hosts file entry"),
        "server.inplace.cleanup_requested" => {
            Some("Started the removal of the old panel after an in-place migration")
        }
        "server.inplace.rollback_requested" => {
            Some("Started the rollback of an in-place migration")
        }
        "server.inplace.verify_requested" => {
            Some("Started the checks of an in-place migration again")
        }
        "server.integrations.put" => Some("Changed an external service connection"),
        "server.integrations.tested" => Some("Tested an external service connection"),
        "server.log_cleanup.ran" => Some("Cleaned up server logs"),
        "server.logs.raw.downloaded" => Some("Downloaded a raw web server log"),
        "server.mail_auth.queued" => Some("Started the DKIM and SPF job"),
        "server.mail_maintenance.repair_requested" => Some("Requested a mailbox permission repair"),
        "server.mail_outbound.lift" => Some("Lifted an outgoing mail hold"),
        "server.mail_policy.advanced_saved" => Some("Saved advanced Postfix options"),
        "server.mail_policy.backup_created" => Some("Created a mail configuration backup"),
        "server.mail_policy.country_saved" => Some("Saved the incoming mail country filter"),
        "server.mail_policy.greylist_saved" => Some("Saved greylisting domains"),
        "server.mail_policy.reset" => Some("Reset the mail configuration"),
        "server.mail_policy.restored" => Some("Restored a mail configuration backup"),
        "server.mail_policy.spamd_saved" => Some("Saved the spam filter startup options"),
        "server.mail_reports.limits_saved" => Some("Saved mail reporting limits"),
        "server.mail_reports.send_limits.put" => Some("Saved mail reporting limits"),
        "server.mailing_lists.password" => Some("Changed a mailing list administrator password"),
        "server.mailx.apply" => Some("Applied the mail server settings"),
        "server.mailx.backups.create" => Some("Created a mail configuration backup"),
        "server.mailx.put" => Some("Changed the mail server settings"),
        "server.mailx.reset" => Some("Reset the mail server settings"),
        "server.mailx.restore" => Some("Restored the mail server settings"),
        "server.maintenance_schedule.saved" => Some("Saved the panel job schedule"),
        "server.metrics_export.put" => Some("Changed the metrics endpoint"),
        "server.metrics_export.saved" => Some("Changed the metrics endpoint"),
        "server.nginx_proxy.cache" => Some("Changed the response cache of accounts"),
        "server.nginx_proxy.cache_disabled" => Some("Turned the response cache off for accounts"),
        "server.nginx_proxy.cache_enabled" => Some("Turned the response cache on for accounts"),
        "server.nginx_proxy.cache_purged" => Some("Purged the response cache of accounts"),
        "server.nginx_proxy.rule_added" => Some("Added a reverse proxy rule"),
        "server.nginx_proxy.rule_removed" => Some("Removed a reverse proxy rule"),
        "server.nodes.invited" => Some("Created a server link code"),
        "server.nodes.joined" => Some("Accepted a server link"),
        "server.nodes.link_failed" => Some("Failed to link a server"),
        "server.nodes.linked" => Some("Linked a server"),
        "server.nodes.migration_dropped" => Some("Removed a server migration"),
        "server.nodes.migration_granted" => Some("Allowed a server to migrate accounts"),
        "server.nodes.migration_received" => Some("Received a server migration grant"),
        "server.nodes.migration_revoked" => Some("Revoked a server migration grant"),
        "server.nodes.pin_announced" => Some("Told linked servers about a renewed certificate"),
        "server.nodes.repinned" => Some("Pinned a new certificate of a linked server"),
        "server.nodes.unlinked" => Some("Unlinked a server"),
        "server.nodes.updated" => Some("Changed a linked server"),
        "server.nodes.verified" => Some("Verified a linked server"),
        "server.notification-templates.reset" => Some("Reset a notification template"),
        "server.notification-templates.saved" => Some("Saved a notification template"),
        "server.notification-templates.tested" => Some("Sent a test notification"),
        "server.notification_templates.reset" => Some("Reset a notification template"),
        "server.notification_templates.save" => Some("Saved a notification template"),
        "server.notifications.tested" => Some("Sent a test notification"),
        "server.notifications.updated" => Some("Updated notification settings"),
        "server.notifications.webhook_key_created" => Some("Created a webhook signing key"),
        "server.openlitespeed.config_applied" => Some("Applied «OpenLiteSpeed» configuration"),
        "server.openlitespeed.config_rolled_back" => {
            Some("Rolled back «OpenLiteSpeed» configuration")
        }
        "server.openlitespeed.service_action" => Some("Controlled the «OpenLiteSpeed» service"),
        "server.ops.resolvers.put" => Some("Saved the server resolvers"),
        "server.ops.system_mail.put" => Some("Saved system mailbox forwarding"),
        "server.ops.update_preferences.put" => Some("Saved the update preferences"),
        "server.panel_access.binding_applied" => Some("Moved the panel address"),
        "server.panel_access.binding_confirmed" => Some("Kept the new panel address"),
        "server.panel_access.binding_reverted" => Some("Went back to the previous panel address"),
        "server.panel_access.certificate_requested" => {
            Some("Requested the certificate of the panel")
        }
        "server.panel_access.gate_saved" => Some("Saved the panel access rules"),
        "server.panel_access.reset" => Some("Reset panel access from the server shell"),
        "server.panel_access.service_requested" => Some("Reloaded or restarted the panel service"),
        "server.panel_tls.saved" => Some("Saved the panel TLS policy"),
        "server.php.dispatch" => Some("Changed the server PHP settings"),
        "server.php.domain.changed" => Some("Changed the PHP settings of a domain"),
        "server.php.ini.updated" => Some("Updated server PHP INI overrides"),
        "server.php_guardian.updated" => Some("Changed the PHP-FPM guardian"),
        "server.plugin.deleted" => Some("Deleted a plugin"),
        "server.plugin.installed" => Some("Installed a plugin package"),
        "server.plugins.delete" => Some("Deleted a plugin"),
        "server.plugins.install" => Some("Installed a plugin package"),
        "server.process.kill_user" => Some("Killed all processes of an account"),
        "server.process.kill_user_requested" => {
            Some("Requested killing all processes of an account")
        }
        "server.process.signal" => Some("Signalled a process"),
        "server.process.signal_requested" => Some("Requested a process signal"),
        "server.quota_init" => Some("Initialized quotas"),
        "server.language_runtime.installed" => Some("Installed a Node.js or Python version"),
        "server.language_runtime.removed" => Some("Removed a Node.js or Python version"),
        "server.ram_disk.created" => Some("Mounted a RAM disk"),
        "server.ram_disk.removed" => Some("Removed a RAM disk"),
        "server.registered_apps.delete" => Some("Removed an application link"),
        "server.registered_apps.save" => Some("Saved an application link"),
        "server.remote_service_ips.saved" => Some("Saved remote service IPs"),
        "server.repair.apply" => Some("Started a repair in the repair center"),
        "server.repair.check" => Some("Started a check of the repair center"),
        "server.repair.night" => Some("Changed the nightly work of the repair center"),
        "server.repair.run" => Some("Started a repair of the system packages"),
        "server.repair.undo" => Some("Took a repair back"),
        "server.restore.checked" => Some("Checked the restore of a lost server"),
        "server.restore.ran" => Some("Restored a lost server"),
        "server.restore.started" => Some("Started the restore of a lost server"),
        "server.resolvers.saved" => Some("Saved the server resolvers"),
        "server.roles.saved" => Some("Changed the server roles"),
        "server.root_password.change_requested" => Some("Requested a root password change"),
        "server.root_password.changed" => Some("Changed the root password"),
        "server.root_password.reset_from_host" => {
            Some("Reset the administrator password from the server")
        }
        "server.saved_command.created" => Some("Added a saved command"),
        "server.saved_command.removed" => Some("Removed a saved command"),
        "server.saved_command.updated" => Some("Changed a saved command"),
        "server.script.created" => Some("Added a library script"),
        "server.script.removed" => Some("Removed a library script"),
        "server.script.updated" => Some("Changed a library script"),
        "server.search_index.rebuilt" => Some("Rebuilt the panel search index"),
        "server.sec.admin_group.change_requested" => {
            Some("Requested an administrator group change")
        }
        "server.sec.admin_group.changed" => Some("Changed the administrator group"),
        "server.sec.antivirus-scope.saved" => Some("Saved the antivirus scanner configuration"),
        "server.sec.auto-dns.saved" => Some("Saved automatic DNS records"),
        "server.sec.autossl.run" => Some("Requested an AutoSSL run"),
        "server.sec.autossl.saved" => Some("Saved AutoSSL settings"),
        "server.sec.cloud-metadata.saved" => Some("Saved access to the cloud metadata address"),
        "server.sec.dispatch" => Some("Changed a server security setting"),
        "server.sec.dns-providers.record_created" => Some("Created a provider DNS record"),
        "server.sec.dns-providers.record_removed" => Some("Removed a provider DNS record"),
        "server.sec.dns-providers.record_updated" => Some("Updated a provider DNS record"),
        "server.sec.external_auth.saved" => Some("Saved the identity providers"),
        "server.sec.external_auth.unlinked" => Some("Removed a linked external identity"),
        "server.sec.fork-bomb.saved" => Some("Saved shell fork bomb protection"),
        "server.sec.outbound-spam.saved" => Some("Saved outbound sending limits"),
        "server.sec.php_functions.updated" => Some("Updated disabled PHP functions"),
        "server.sec.process-killer.saved" => Some("Saved the background process killer"),
        "server.sec.security_questions.reset" => Some("Reset the security questions of a user"),
        "server.sec.security_questions.saved" => Some("Saved the verified-address policy"),
        "server.sec.security-updates.saved" => Some("Saved the daily security updates"),
        "server.sec.domain-proof.saved" => Some("Saved whether accounts prove their domains"),
        "server.sec.smtp-restrictions.saved" => Some("Saved outbound SMTP restrictions"),
        "server.sec.ssh_autoban.unban" => Some("Unbanned an SSH address"),
        "server.sec.ssh_autoban.updated" => Some("Updated the SSH auto-ban rule"),
        "server.sec.traceroute.saved" => Some("Saved traceroute access"),
        "server.sec.waf-rules.deployed" => Some("Deployed custom firewall rules"),
        "server.sec.waf-rules.discarded" => Some("Discarded staged firewall rules"),
        "server.sec.waf-rules.saved" => Some("Saved custom firewall rules"),
        "server.sec.bad-addresses.fetched" => Some("Fetched a list of bad addresses"),
        "server.sec.bad-addresses.crowdsec" => Some("Linked CrowdSec to the firewall"),
        "server.sec.bad-addresses.saved" => Some("Changed the lists of bad addresses"),
        "server.sec.outgoing.saved" => Some("Changed the outgoing connections of accounts"),
        "server.sec.waf-vendors.installed" => Some("Installed a firewall rule vendor"),
        "server.sec.waf-vendors.removed" => Some("Removed a firewall rule vendor"),
        "server.sec.waf-vendors.saved" => Some("Saved firewall rule vendors"),
        "server.sec.webdisk-tls.saved" => Some("Saved Web Disk TLS settings"),
        "server.security_tools.antivirus_deleted" => {
            Some("Deleted an infected file from an account")
        }
        "server.security_tools.antivirus_quarantined" => {
            Some("Quarantined a flagged file from an account")
        }
        "server.security_tools.cleaner" => Some("Changed the nightly work of the site cleaner"),
        "server.security_tools.cleaner.check" => Some("Started a check of the websites"),
        "server.security_tools.cleaner.clean" => Some("Cleaned a website"),
        "server.security_tools.cleaner.keep" => Some("Decided whether a found file is harmful"),
        "server.security_tools.cleaner.keys" => Some("Gave a WordPress new secret keys"),
        "server.security_tools.cleaner.restore" => Some("Put an original back into a website"),
        "server.security_tools.cleaner.rules" => Some("Saved the rules that read website files"),
        "server.security_tools.cleaner.update" => Some("Updated a WordPress program"),
        "server.security_tools.reputation.check" => {
            Some("Asked the block lists about the addresses of this server")
        }
        "server.security_tools.cloudflare-waf.connect" => {
            Some("Connected the protection of a site with Cloudflare")
        }
        "server.security_tools.cloudflare-waf.disconnect" => {
            Some("Disconnected the protection of a site from Cloudflare")
        }
        "server.security_tools.cloudflare-waf.fix" => Some("Strengthened a Cloudflare setting"),
        "server.security_tools.cloudflare-waf.only" => {
            Some("Changed whether a site answers only through Cloudflare")
        }
        "server.security_tools.waf-sensor.decide" => Some("Decided what a site sensor found"),
        "server.security_tools.waf-sensor.phase" => Some("Changed the phase of a site sensor"),
        "server.security_tools.waf-sensor.release" => Some("Let a held visitor into a site again"),
        "server.security_updates.run" => Some("Ran the daily security updates"),
        "server.services.pear" => Some("Changed a PEAR package"),
        "server.services.pear_change" => Some("Changed a PEAR package"),
        "server.services.process_killer" => Some("Ran the background process killer"),
        "server.services.process_killer_run" => Some("Ran the background process killer"),
        "server.services.read" => Some("Read a services observation"),
        "server.settings.put" => Some("Updated server settings"),
        "server.settings.updated" => Some("Updated server settings"),
        "server.settings.web_refused" => {
            Some("Kept the previous web server directives after a failed test")
        }
        "server.skeleton.removed" => Some("Removed a skeleton file"),
        "server.skeleton.saved" => Some("Saved a skeleton file"),
        "server.source_build.rebuild" => {
            Some("Rebuilt a source-built module after a package update")
        }
        "server.ssh.jail.updated" => Some("Changed the login shell isolation"),
        "server.ssh.login_alarm" => Some("Changed the SSH login alarm"),
        "server.ssh.settings.refused" => Some("SSH sign-in settings were refused"),
        "server.ssh.settings.updated" => Some("Changed the SSH sign-in settings"),
        "server.ssl.service_certificate" => Some("Changed the certificate of a service"),
        "server.standby.returned" => Some("Returned the accounts to the primary server"),
        "server.standby.saved" => Some("Changed the standby server set-up"),
        "server.standby.stopped" => Some("Stopped following the primary server"),
        "server.standby.switched" => Some("Switched the accounts over to this server"),
        "server.standby.synced" => Some("Copied the accounts of the primary server"),
        "server.support.bundle_downloaded" => Some("Downloaded a support bundle"),
        "server.swap.changed" => Some("Changed the swap file"),
        "server.system_files.changed" => Some("Found changed program files of the system"),
        "server.system_mail.saved" => Some("Saved system mailbox forwarding"),
        "server.system_user.password_changed" => Some("Changed a system user password"),
        "server.task.created" => Some("Added a server task"),
        "server.task.log_cleared" => Some("Cleared a server task log"),
        "server.task.removed" => Some("Removed a server task"),
        "server.task.run_requested" => Some("Ran a server task"),
        "server.task.updated" => Some("Changed a server task"),
        "server.theme.cloned" => Some("Cloned a theme"),
        "server.theme.deleted" => Some("Deleted a theme package"),
        "server.theme.installed" => Some("Installed a theme package"),
        "server.themes.clone" => Some("Cloned a theme"),
        "server.themes.delete" => Some("Deleted a theme package"),
        "server.themes.install" => Some("Installed a theme package"),
        "server.timezone.changed" => Some("Changed the server time zone"),
        "server.trigger.created" => Some("Added an event trigger"),
        "server.trigger.removed" => Some("Removed an event trigger"),
        "server.trigger.updated" => Some("Changed an event trigger"),
        "server.trusted_proxies.applied" => Some("Activated the trusted proxy policy"),
        "server.trusted_proxies.saved" => Some("Saved the trusted proxy policy"),
        "server.tuning.apply" => Some("Applied the server tuning"),
        "server.tuning.revert" => Some("Reverted the server tuning"),
        "server.tweak_settings.put" => Some("Changed the tweak settings"),
        "server.update_preferences.saved" => Some("Saved the update preferences"),
        "server.upgrade.check" => Some("Checked for a new release"),
        "server.upgrade.fetch" => Some("Requested a published release"),
        "server.upgrade.packages" => Some("Requested the packages of the installed release"),
        "server.upgrade.preflight" => Some("Ran upgrade preflight"),
        "server.upgrade.read" => Some("Read upgrade status"),
        "server.upgrade.start" => Some("Requested an upgrade"),
        "server.users_email.sent" => Some("Emailed all users"),
        "server.watchdog.updated" => Some("Changed the service watchdog"),
        "server.web_stack.applied" => Some("Applied server web stack profile and limits"),
        "server.web_stats.process_requested" => Some("Started a web statistics run for an account"),
        "server.web_stats.put" => Some("Updated the web statistics configuration"),
        "server.web_stats.reseller_locks_saved" => {
            Some("Updated the statistics engine locks of a reseller")
        }
        "server.web_stats.saved" => Some("Updated the web statistics configuration"),
        "server.web_template.reverted" => Some("Restored a shipped web template"),
        "server.web_template.saved" => Some("Saved a web template"),
        "service_user.created" => Some("Created service user"),
        "service_user.deleted" => Some("Deleted service user"),
        "service_user.updated" => Some("Updated service user"),
        "service_users.create" => Some("Created service user"),
        "service_users.delete" => Some("Deleted service user"),
        "service_users.update" => Some("Updated service user"),
        "services.manager.requested" => Some("Requested a service management job"),
        "setup.wizard.completed" => Some("Finished the setup wizard"),
        "software.container.catalog" => Some("Updated the container app catalog"),
        "software.container.op" => Some("Changed a rootless container store"),
        "software.container.policy" => Some("Changed the container trust policy"),
        "ssl_store.created" => Some("Created SSL keys, requests or certificates"),
        "ssl_store.imported" => Some("Imported an SSL key or certificate"),
        "ssl_store.removed" => Some("Deleted a stored SSL item"),
        "ssl_store.renamed" => Some("Renamed a stored SSL item"),
        "ssl_store.service_installed" => {
            Some("Installed a stored certificate for the mail services")
        }
        "account.wordpress" => Some("Changed a WordPress site"),
        "standby.close" => Some("Took the standby copy of an account out of use"),
        "standby.open" => Some("Put the standby copy of an account into use"),
        "wordpress.sign_in" => Some("Asked to open WordPress"),
        "wordpress.sign_in_failed" => Some("WordPress sign-in failed"),
        "wordpress.signed_in" => Some("Signed in to WordPress"),
        "applications.add" => Some("Prepared a site for an application"),
        "applications.job" => Some("Started a change of an application"),
        "applications.settle" => Some("Finished a change of an application"),
        "site_copies.record" => Some("Started a copy of a site"),
        "databases.site_copy" => Some("Created the databases of a site copy"),
        "databases.site_copy_settle" => Some("Finished a copy of a site"),
        "databases.site_copy_delete" => Some("Deleted a staging copy"),
        "team.create" => Some("Added a team member"),
        "team.delete" => Some("Removed a team member"),
        "team.login" => Some("Team member signed in"),
        "team.password-link" => Some("Created a team member password link"),
        "team.password_set" => Some("Team member set a password"),
        "team.reinstate" => Some("Reinstated a team member"),
        "team.revoke-sessions" => Some("Signed a team member out"),
        "team.suspend" => Some("Suspended a team member"),
        "team.update" => Some("Changed a team member"),
        "temporary_login.created" => Some("Created a temporary sign-in link"),
        "temporary_login.opened" => Some("Opened a temporary session"),
        "temporary_login.refused" => Some("Refused a temporary session request"),
        "temporary_login.request" => Some("Temporary session request"),
        "temporary_login.revoked" => Some("Revoked a temporary sign-in link"),
        "transfer.account.cutover" => Some("Finished the cutover of a live transfer"),
        "transfer.account.frozen" => Some("Froze the source of a live transfer"),
        "transfer.account.live_reverted" => Some("Reverted the cutover of an account"),
        "transfer.account.synced" => Some("Finished the final sync of a live transfer"),
        "transfer.completed" => Some("Finished a transfer"),
        "transfer.execution.reverted" => Some("Reverted a live transfer"),
        "transfer.live.cutover" => Some("Cut an account over to its destination"),
        "transfer.live.frozen" => Some("Suspended an account for its final sync"),
        "transfer.live.reverted" => Some("Took back a live transfer on the source"),
        "transfer.run.finished" => Some("Finished a transfer"),
        "transfer.run.stop_requested" => Some("Asked a transfer to stop"),
        "transfer.session.deleted" => Some("Removed a cancelled transfer session"),
        "transfers.accounts.certificates" => Some("Imported the certificates of an account"),
        "transfers.accounts.import" => Some("Imported an account from another server"),
        "transfers.accounts.tasks" => Some("Switched the scheduled tasks of a moved account"),
        "transfers.cpanel_imports.account" => Some("Changed the account of an import"),
        "transfers.cpanel_imports.certificates" => Some("Imported the certificates of an account"),
        "transfers.cpanel_imports.complete" => Some("Finished an account import"),
        "transfers.cpanel_imports.create" => Some("Added an account archive to import"),
        "transfers.cpanel_imports.discard" => Some("Discarded an account import"),
        "transfers.cpanel_imports.stop" => Some("Stopped moving accounts from a source server"),
        "transfers.cpanel_imports.fetch" => Some("Requested account archives from another server"),
        "transfers.cpanel_imports.import" => Some("Imported an account archive"),
        "transfers.cpanel_imports.put" => Some("Changed the choices of an account import"),
        "transfers.cpanel_imports.switch" => {
            Some("Switched an imported account between its servers")
        }
        "transfers.cpanel_imports.sync" => Some("Copied the latest changes of an imported account"),
        "transfers.cpanel_packages.import" => Some("Imported hosting plans"),
        "transfers.cpanel_settings.apply" => Some("Applied the settings of another server"),
        "transfers.credentials.create" => Some("Saved a transfer credential"),
        "transfers.credentials.delete" => Some("Deleted a transfer credential"),
        "transfers.inplace_imports.certificates" => Some("Imported the certificates of an account"),
        "transfers.inplace_imports.forget" => Some("Returned an adopted account to its panel"),
        "transfers.inplace_imports.import" => Some("Adopted an account already on this server"),
        "transfers.inplace_imports.settle" => Some("Finished an account import"),
        "transfers.live.cutover" => Some("Switched a live transfer to the new server"),
        "transfers.live.freeze" => Some("Froze an account for its live transfer"),
        "transfers.live.revert" => Some("Returned a live transfer to this server"),
        "transfers.sessions.create" => Some("Created a transfer session"),
        "transfers.sessions.delete" => Some("Removed a cancelled transfer session"),
        "transfers.sessions.discovered" => Some("Read the accounts of another server"),
        "transfers.sessions.update" => Some("Changed a transfer session"),
        "ui_preferences.put" => Some("Updated own display preferences"),
        "upgrade.failed" => Some("Upgrade failed"),
        "upgrade.handoff_accepted" => Some("Handed an upgrade to the coordinator"),
        "upgrade.handoff_failed" => Some("Upgrade handoff was not confirmed"),
        "upgrade.handoff_requested" => Some("Requested an upgrade handoff"),
        "upgrade.packages_queued" => Some("Queued the packages of the installed release"),
        "upgrade.recovered" => Some("Recovered an upgrade"),
        "upgrade.recovery_observed" => Some("Observed an upgrade recovery state"),
        "upgrade.refused" => Some("Refused an upgrade"),
        "upgrade.retirement_pending" => Some("Upgrade awaits lifecycle retirement"),
        "upgrade.rollback_failed" => Some("Upgrade rollback failed"),
        "upgrade.rolled_back" => Some("Rolled back an upgrade"),
        "upgrade.start_accepted" => Some("Upgrade start was accepted"),
        "upgrade.start_requested" => Some("Requested an upgrade start"),
        "upgrade.started" => Some("Started an upgrade"),
        "upgrade.succeeded" => Some("Finished an upgrade"),
        "web_features.directory_privacy.updated" => Some("Updated directory privacy"),
        "web_stats.account.put" => Some("Updated the web statistics engines of a site"),
        "webmail.attachment.downloaded" => Some("Downloaded an attachment"),
        "webmail.boxtrapper.lists_saved" => Some("Saved the BoxTrapper sender lists from webmail"),
        "webmail.boxtrapper.queue_action" => Some("Acted on the BoxTrapper queue from webmail"),
        "webmail.boxtrapper.updated" => Some("Updated BoxTrapper settings from webmail"),
        "webmail.calendar.share_revoked" => Some("Revoked a calendar share"),
        "webmail.calendar.shared" => Some("Shared a calendar"),
        "webmail.contact.metadata_written" => Some("Saved contact details"),
        "webmail.disk_usage.cleanup" => Some("Deleted messages with Email Disk Usage"),
        "webmail.disk_usage.purge" => Some("Deleted messages with Email Disk Usage"),
        "webmail.draft.saved" => Some("Saved a draft"),
        "webmail.folders.delete" => Some("Deleted a mail folder"),
        "webmail.forwarders.update" => Some("Changed own mailbox forwarding"),
        "webmail.identity.created" => Some("Created a mail identity"),
        "webmail.inbox.delete" => Some("Deleted messages"),
        "webmail.inbox.report" => Some("Reported a message as spam or not spam"),
        "webmail.mailbox-settings.updated" => Some("Changed mailbox contact and delivery settings"),
        "webmail.mailing_list.member_added" => {
            Some("Added a mailing list member as list administrator")
        }
        "webmail.mailing_list.member_removed" => {
            Some("Removed a mailing list member as list administrator")
        }
        "webmail.mailing_list.moderated" => Some("Decided held mailing list messages as moderator"),
        "webmail.mailing_list.subscribed" => Some("Subscribed the mailbox to a mailing list"),
        "webmail.mailing_list.unsubscribed" => Some("Unsubscribed the mailbox from a mailing list"),
        "webmail.mailing_lists.admin_signin" => Some("Signed in as a mailing list administrator"),
        "webmail.mailing_lists.members" => Some("Changed the members of a mailing list"),
        "webmail.mailing_lists.subscription" => Some("Changed own mailing list subscription"),
        "webmail.message.sent" => Some("Sent a message"),
        "webmail.messages.create" => Some("Saved a draft"),
        "webmail.messages.delete" => Some("Deleted messages"),
        "webmail.app_password_created" => Some("Created a device password"),
        "webmail.app_password_removed" => Some("Removed a device password"),
        "webmail.app_passwords_only_changed" => {
            Some("Changed which passwords mail programs may use")
        }
        "webmail.password_changed" => Some("Changed own mailbox password"),
        "webmail.search_index.rebuild_requested" => Some("Requested a search index rebuild"),
        "webmail.send" => Some("Sent a message"),
        "webmail.spam_preferences.update" => Some("Saved own mailbox spam preferences"),
        "webmail.spam_preferences.updated" => Some("Saved own mailbox spam preferences"),
        "webmail.spam_report" => Some("Reported a message as spam or not spam"),
        "webmail.vacation.updated" => Some("Updated a vacation reply"),
        _ => None,
    }
}

fn extract_peer_uid(
    actor: Option<&str>,
    detail: Option<&BTreeMap<String, Value>>,
) -> Option<String> {
    if let Some(d) = detail
        && let Some(v) = d.get("peerUid")
        && let Some(n) = v.as_u64()
        && n <= u32::MAX as u64
    {
        return Some(n.to_string());
    }
    if let Some(raw) = actor {
        let trimmed = raw.trim();
        if let Some(digits) = trimmed.strip_prefix("uid:")
            && !digits.is_empty()
            && digits.bytes().all(|b| b.is_ascii_digit())
        {
            return Some(digits.to_string());
        }
    }
    None
}

/// Whether the action's name holds `text`, in any language of the interface.
pub fn audit_label_matches(action: &str, text: &str) -> bool {
    let text = text.trim().to_lowercase();
    [Locale::En, Locale::Ar].iter().any(|locale| {
        audit_action_label(action, *locale, None, None)
            .to_lowercase()
            .contains(&text)
    })
}

pub fn audit_action_label(
    action: &str,
    locale: Locale,
    actor: Option<&str>,
    detail: Option<&BTreeMap<String, Value>>,
) -> String {
    let t = translator(locale);
    let msgid = audit_label_msgid(action).unwrap_or(RECORDED_EVENT_MSGID);
    let base = t.t(msgid);
    if action == "agent.peer_denied"
        && let Some(uid) = extract_peer_uid(actor, detail)
    {
        return format!("{base} (uid {uid})");
    }
    base
}

// ---- Audit Secret Redaction (`packages/core/src/rules/audit.ts`) ----------------------------

fn redact_key_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)pass|pwd|secret|token|key|auth|cookie|credential|otp|jwt|salt|signature|private",
        )
        .expect("valid redact key re")
    })
}

fn escape_controls(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        let code = ch as u32;
        if code <= 0x1f
            || (0x7f..=0x9f).contains(&code)
            || (0x2028..=0x202e).contains(&code)
            || (0x2066..=0x2069).contains(&code)
            || code == 0xfeff
        {
            out.push_str(&format!("\\u{code:04x}"));
        } else {
            out.push(ch);
        }
    }
    out
}

pub fn clean_string(s: &str, max: usize) -> String {
    let prefix: String = s.chars().take(max.saturating_add(1)).collect();
    let escaped = escape_controls(&prefix);
    let count = escaped.chars().count();
    if count > max {
        let head: String = escaped.chars().take(max).collect();
        format!("{head}...[truncated]")
    } else {
        escaped
    }
}

pub fn redact_inline_secrets(s: &str) -> String {
    static PEM_RE: OnceLock<Regex> = OnceLock::new();
    static URL_RE: OnceLock<Regex> = OnceLock::new();
    static AUTH_RE: OnceLock<Regex> = OnceLock::new();
    static ASSIGN_RE: OnceLock<Regex> = OnceLock::new();

    let pem_re = PEM_RE.get_or_init(|| {
        Regex::new(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?(?:-----END [A-Z0-9 ]*PRIVATE KEY-----|$)")
            .expect("valid pem re")
    });
    let url_re = URL_RE.get_or_init(|| {
        Regex::new(r"(?i)\b([a-z][a-z0-9+.-]*://)[^\s/?#]*@").expect("valid url userinfo re")
    });
    let auth_re = AUTH_RE.get_or_init(|| {
        Regex::new(r"(?i)\b(Bearer|Basic|Token)\s+[A-Za-z0-9._~+/=-]{16,}")
            .expect("valid auth scheme re")
    });
    let assign_re = ASSIGN_RE.get_or_init(|| {
        Regex::new(r##"(?i)([A-Za-z0-9_.-]*(?:pass|pwd|secret|token|apikey|api_key|api-key|access_key|private_key)[A-Za-z0-9_.-]*["']?\s*[=:]\s*)("[^"]*"|'[^']*'|[^\s"'&;,)}\]]+)"##)
            .expect("valid assign re")
    });

    let step1 = pem_re.replace_all(s, REDACTED);
    let step2 = url_re.replace_all(&step1, format!("${{1}}{REDACTED}@"));
    let step3 = auth_re.replace_all(&step2, format!("${{1}} {REDACTED}"));
    assign_re
        .replace_all(&step3, format!("${{1}}{REDACTED}"))
        .into_owned()
}

fn clean_value(s: &str, max: usize) -> String {
    let head: String = s.chars().take(max.saturating_mul(4)).collect();
    clean_string(&redact_inline_secrets(&head), max)
}

#[derive(Clone, Copy)]
struct PassBudget {
    string_max: usize,
    items_max: usize,
    depth_max: usize,
}

const BUDGETS: [PassBudget; 3] = [
    PassBudget {
        string_max: MAX_AUDIT_STRING,
        items_max: 200,
        depth_max: 8,
    },
    PassBudget {
        string_max: 256,
        items_max: 32,
        depth_max: 4,
    },
    PassBudget {
        string_max: 64,
        items_max: 8,
        depth_max: 2,
    },
];

struct PassState {
    budget: PassBudget,
    bytes: usize,
}

impl PassState {
    fn spend(&mut self, s: String) -> std::result::Result<String, ()> {
        self.bytes = self.bytes.saturating_add(s.len()).saturating_add(6);
        if self.bytes > MAX_AUDIT_DETAIL_BYTES {
            Err(())
        } else {
            Ok(s)
        }
    }
}

fn redact_value(
    value: &Value,
    depth: usize,
    state: &mut PassState,
) -> std::result::Result<Value, ()> {
    match value {
        Value::Null | Value::Bool(_) => Ok(value.clone()),
        Value::Number(n) => Ok(Value::Number(n.clone())),
        Value::String(s) => Ok(Value::String(
            state.spend(clean_value(s, state.budget.string_max))?,
        )),
        Value::Array(arr) => {
            if depth >= state.budget.depth_max {
                return Ok(Value::String("[Truncated]".to_string()));
            }
            let mut out = Vec::with_capacity(arr.len().min(state.budget.items_max) + 1);
            for item in arr.iter().take(state.budget.items_max) {
                out.push(redact_value(item, depth + 1, state)?);
            }
            if arr.len() > state.budget.items_max {
                out.push(Value::String(format!(
                    "[{} more]",
                    arr.len() - state.budget.items_max
                )));
            }
            Ok(Value::Array(out))
        }
        Value::Object(obj) => {
            if depth >= state.budget.depth_max {
                return Ok(Value::String("[Truncated]".to_string()));
            }
            redact_object(obj, depth + 1, state)
        }
    }
}

fn redact_object(
    obj: &Map<String, Value>,
    depth: usize,
    state: &mut PassState,
) -> std::result::Result<Value, ()> {
    let key_re = redact_key_re();
    let mut out = Map::new();
    let key_max = state.budget.string_max.min(128);
    for (key, val) in obj.iter().take(state.budget.items_max) {
        let k = state.spend(clean_string(key, key_max))?;
        let principal_identity = key == "rootPrincipalId" && val.as_str().is_some_and(is_uuid);
        if key_re.is_match(key)
            && !matches!(val, Value::Null | Value::Bool(_))
            && !principal_identity
        {
            out.insert(k, Value::String(REDACTED.to_string()));
            continue;
        }
        out.insert(k, redact_value(val, depth, state)?);
    }
    if obj.len() > state.budget.items_max {
        out.insert(
            "[more]".to_string(),
            Value::Number((obj.len() - state.budget.items_max).into()),
        );
    }
    Ok(Value::Object(out))
}

pub fn redact_secrets(detail: &BTreeMap<String, Value>) -> BTreeMap<String, Value> {
    let mut map = Map::new();
    for (k, v) in detail {
        map.insert(k.clone(), v.clone());
    }
    for budget in BUDGETS {
        let mut state = PassState { budget, bytes: 0 };
        if let Ok(Value::Object(out)) = redact_object(&map, 0, &mut state)
            && let Ok(serialized) = serde_json::to_string(&out)
            && serialized.len() <= MAX_AUDIT_DETAIL_BYTES
        {
            return out.into_iter().collect();
        }
    }
    let mut fallback = BTreeMap::new();
    fallback.insert(
        "[truncated]".to_string(),
        Value::String(format!("detail exceeded {MAX_AUDIT_DETAIL_BYTES} bytes")),
    );
    fallback.insert("keys".to_string(), Value::Number(detail.len().into()));
    fallback
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::source_message;

    /// The actions of the label table, read from this file's `"action" => Some(` arms.
    fn actions() -> Vec<String> {
        let arm = Regex::new(r#"(?m)^\s*"([^"]+)" =>\s*(?:\{\s*)?Some\("#).unwrap();
        arm.captures_iter(include_str!("audit.rs"))
            .map(|c| c[1].to_owned())
            .collect()
    }

    #[test]
    fn every_label_reads_in_arabic() {
        let actions = actions();
        assert!(actions.len() > 700, "{} labels read", actions.len());
        let ar = translator(Locale::Ar);
        for action in actions {
            let label = audit_label_msgid(&action).unwrap_or_else(|| panic!("{action}"));
            assert_ne!(ar.t(label), source_message(label), "{action} has no Arabic");
        }
    }

    /// Every change the API saves and every event it or the agent records by name has a label, so
    /// no reader sees "Recorded event" for something the panel itself did.
    #[test]
    fn every_recorded_action_is_named() {
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut folders = vec![
            crates.join("xpanel-api/src"),
            crates.join("xpanel-agent/src"),
        ];
        let named = Regex::new(
            r#"(?:\.store_mutate\(\s*[^",]+,\s*|\baction:\s*)"([a-z0-9_-]+(?:\.[a-z0-9_-]+)+)""#,
        )
        .unwrap();
        let mut seen = 0;
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let source = std::fs::read_to_string(&path).unwrap();
                    let source = source.split("\n#[cfg(test)]").next().unwrap_or_default();
                    for found in named.captures_iter(source) {
                        seen += 1;
                        let action = &found[1];
                        assert!(
                            audit_label_msgid(action).is_some(),
                            "{action} of {} has no label",
                            path.display()
                        );
                    }
                }
            }
        }
        assert!(seen > 250, "{seen} actions read");
    }

    #[test]
    fn the_server_assistant_s_events_are_named() {
        for event in [
            "policy",
            "queued",
            "rejected",
            "accepted",
            "completed",
            "verify",
            "acknowledged",
            "rolled-back",
            "unconfirmed",
            "unavailable",
        ] {
            let action = format!("ops.{event}");
            assert!(audit_label_msgid(&action).is_some(), "{action}");
            assert_ne!(
                audit_action_label(&action, Locale::Ar, None, None),
                translator(Locale::Ar).t(RECORDED_EVENT_MSGID),
                "{action}"
            );
        }
    }
}
