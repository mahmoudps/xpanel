//! Audit action labels, bilingual HTML formatting, and secret redaction
//! matching `packages/core/src/audit-labels.ts` and `packages/core/src/rules/audit.ts`.

use crate::i18n::{Locale, LocaleDirection, MessageValue, msgctxt, translator};
use crate::validation::{has_control_chars, is_uuid};
use crate::{ErrorCode, Principal, Result, XpanelError};
use regex::Regex;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

pub const REDACTED: &str = "[REDACTED]";
pub const MAX_AUDIT_STRING: usize = 2048;
pub const MAX_AUDIT_DETAIL_BYTES: usize = 32 * 1024;
pub const RECORDED_EVENT_MSGID: &str = "Recorded event";

/// Returns the canonical gettext msgid (or context-qualified key) for a known audit action.
pub fn audit_label_msgid(action: &str) -> Option<&'static str> {
    match action {
        "account.announcement.dismissed" => Some("Dismissed an announcement"),
        "account.application.recovered" => Some("Recovered an application change"),
        "account.bandwidth_limit_lifted" => Some("Lifted the bandwidth limit page for an account"),
        "account.bandwidth_limited" => {
            Some("Served the bandwidth limit page for an account over its monthly limit")
        }
        "account.bandwidth_relief.configuration_failed" => {
            Some("Bandwidth relief failed on the host")
        }
        "account.bandwidth.relieved" => {
            Some("Relieved an account from its bandwidth limit until 00:00 UTC")
        }
        "account.bandwidth.reset" => Some("Reset a custom bandwidth limit to the package value"),
        "account.contact.updated" => Some("Updated an account contact"),
        "account.create.configuration_failed" => Some("Account creation failed on the host"),
        "account.cron.mailto_cleared" => Some("Cleared the cron notification address"),
        "account.cron.mailto_updated" => Some("Updated the cron notification address"),
        "account.database.charset_updated" => Some("Updated database character set and collation"),
        "account.desired.created" => Some("Requested an account"),
        "account.desired.suspended" => Some("Requested a suspension"),
        "account.desired.unsuspended" => Some("Requested an unsuspension"),
        "account.desired.updated" => Some("Requested an account update"),
        "account.directory_privacy.saved" => Some("Saved directory privacy"),
        "account.domain.force_https_updated" => Some("Updated Force HTTPS redirect for a domain"),
        "account.domain.primary_renamed" => Some("Renamed the account primary domain"),
        "account.domain.redirect_updated" => Some("Updated domain HTTP redirect rules"),
        "account.edge_cache.disabled" => Some("Turned the website response cache off"),
        "account.edge_cache.enabled" => Some("Turned the website response cache on"),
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
        "account.git.remove" => Some("Removed a repository registration"),
        "account.git.rollback" => Some("Rolled back an account Git deployment"),
        "account.git.webhook" => Some("Triggered an account Git deployment via webhook"),
        "account.git.webhook-rotate" => Some("Rotated a Git deployment webhook secret"),
        "account.images.convert" => Some("Converted images"),
        "account.images.scale" => Some("Resized an image"),
        "account.images.thumbnail" => Some("Made thumbnails"),
        "account.ip_blocker.added" => Some("Blocked addresses for the account websites"),
        "account.ip_blocker.removed" => Some("Removed a blocked address"),
        "account.ip.changed" => Some("Changed a site's IP address"),
        "account.ipv6.assigned" => Some("Assigned an IPv6 address to an account"),
        "account.leech_protection.removed" => Some("Removed a login limit from a protected folder"),
        "account.leech_protection.saved" => Some("Saved a login limit for a protected folder"),
        "account.leech_protection.triggered" => {
            Some("A protected folder user passed the login limit")
        }
        "account.limits.configuration_failed" => Some("Account limit change failed on the host"),
        "account.limits.updated" => Some("Changed the limits of an account"),
        "account.logs.settings.updated" => Some("Saved raw access log archive settings"),
        "account.owner_changed" => Some("Changed an account owner"),
        "account.packages.reinstall" => Some("Reinstalled a PEAR package"),
        "account.packages.update" => Some("Updated a PEAR package"),
        "account.password_change.cleared" => Some("Cleared a required password change"),
        "account.password_change.forced" => Some("Required a password change"),
        "account.password.changed" => Some("Changed an account password"),
        "account.perl-modules.install" => Some("Installed a Perl module"),
        "account.perl-modules.reinstall" => Some("Reinstalled a Perl module"),
        "account.perl-modules.uninstall" => Some("Removed a Perl module"),
        "account.pgp.delete" => Some("Removed account OpenPGP keys"),
        "account.pgp.generate" => Some("Generated account OpenPGP keys"),
        "account.pgp.import" => Some("Imported account OpenPGP keys"),
        "account.php.ini.updated" => Some("Updated domain PHP INI overrides"),
        "account.plan_changed" => Some("Changed an account plan"),
        "account.provision.host_recovery_attested" => {
            Some("Attested recovery of an interrupted account provisioning")
        }
        "account.provisioned" => Some("Provisioned an account"),
        "account.proxy_project.created" => Some("Created a standalone proxy project"),
        "account.proxy_project.deleted" => Some("Deleted a standalone proxy project"),
        "account.proxy_project.rule_added" => Some("Added a proxy project routing rule"),
        "account.proxy_project.rule_removed" => Some("Removed a proxy project routing rule"),
        "account.proxy_project.updated" => Some("Updated a standalone proxy project"),
        "account.proxy_rule.added" => Some("Added a path-scoped site proxy rule"),
        "account.proxy_rule.removed" => Some("Removed a path-scoped site proxy rule"),
        "account.proxy_rule.updated" => Some("Updated a path-scoped site proxy rule"),
        "account.rearrange.recovered" => Some("Settled an interrupted account move"),
        "account.rearrange.started" => Some("Started moving an account to another home"),
        "account.runtime.compression.save" => Some("Changed site compression"),
        "account.runtime.project.save" => Some("Saved a Go or Java project"),
        "account.runtime.pyenv.create" => Some("Created a Python environment"),
        "account.runtime.pyenv.remove" => Some("Removed a Python environment"),
        "account.runtime.webapp.configure" => Some("Configured a web app"),
        "account.runtime.webapp.deploy" => Some("Deployed a web app"),
        "account.runtime.webapp.mode" => Some("Changed a web app run mode"),
        "account.runtime.webapp.redeploy" => Some("Redeployed a web app"),
        "account.runtime.webapp.stage" => Some("Staged a web app"),
        "account.skeleton.copied" => Some("Copied the skeleton into a new account"),
        "account.suspend.configuration_failed" => Some("Account suspension failed on the host"),
        "account.suspended" => Some("Suspended an account"),
        "account.terminated" => Some("Terminated an account"),
        "account.unsuspend.configuration_failed" => Some("Account unsuspension failed on the host"),
        "account.unsuspended" => Some("Unsuspended an account"),
        "account.update.configuration_failed" => Some("Account update failed on the host"),
        "account.web_stats.metrics_saved" => Some("Updated the web statistics engines of a site"),
        "account.website-backup.create" => Some("Backed up a website"),
        "account.website-backup.extract" => Some("Extracted a website backup"),
        "account.website-backup.restore" => Some("Restored a website backup"),
        "accounts.repair_submitted" => Some("Started an account repair"),
        "admin.preferences.updated" => Some("Updated own display preferences"),
        "agent.access_denied" => Some("Denied agent access"),
        "agent.internal_error" => Some("Recorded an agent error"),
        "agent.peer_denied" => Some("Agent refused a request from an unauthorized local user"),
        "api.call" => Some("Called the API with a token"),
        "api.internal_error" => Some("Recorded an internal error"),
        "app.installed" => Some("Installed an application"),
        "app.staging.cloned" => Some("Cloned a staging site"),
        "app.staging.pushed" => Some("Pushed a staging site"),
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
        "backup.schedule.updated" => Some("Updated a backup schedule"),
        "backup.snapshot.created" => Some("Created a backup snapshot"),
        "certificate.candidate_written" => Some("Saved a certificate candidate"),
        "certificate.issued" => Some("Issued a certificate"),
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
        "cron.host_run_requested" => Some("Requested a cron job run"),
        "database_user.created" => Some("Created a database user"),
        "database_user.deleted" => Some("Deleted a database user"),
        "database_user.password_changed" => Some("Changed a database user password"),
        "database_user.postgresql.created" => Some("Created a «PostgreSQL» user"),
        "database_user.postgresql.deleted" => Some("Deleted a database user"),
        "database_user.postgresql.password_changed" => Some("Changed a password"),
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
        "dns.dnssec.rollover_finish" => Some("Finished a DNSSEC key rollover"),
        "dns.dnssec.rollover_start" => Some("Started a DNSSEC key rollover"),
        "dns.dynamic.created" => Some("Created a Dynamic DNS credential"),
        "dns.dynamic.deleted" => Some("Removed a Dynamic DNS credential"),
        "dns.dynamic.rotated" => Some("Rotated a Dynamic DNS credential"),
        "dns.dynamic.updated" => Some("Updated a Dynamic DNS record"),
        "dns.email_auth.batch_provisioned" => Some("Provisioned email authentication"),
        "dns.template.applied" => Some("Applied a «DNS» template"),
        "dns.tools.check_submitted" => Some("Queued «DNS» zone checks"),
        "dns.zone.deleted" => Some("Deleted a «DNS» zone"),
        "dns.zone.saved" => Some("Saved a «DNS» zone"),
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
        "email.disk_usage.cleanup" => Some("Deleted messages with Email Disk Usage"),
        "feature_list.created" => Some("Created a feature list"),
        "file_share.link_created" => Some("Created a file share link"),
        "file_share.link_revoked" => Some("Revoked a file share link"),
        "file_share.link_used" => Some("Downloaded a file through a share link"),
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
        "firewall.policy.updated" => Some("Changed the firewall switch or ping response"),
        "firewall.rule.created" => Some("Created a firewall rule"),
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
        "lifecycle.cpanel_import" => Some("Imported from «cPanel»"),
        "lifecycle.transfer" => Some("Started a transfer"),
        "mail.autoresponder.deleted" => Some("Deleted an autoresponder"),
        "mail.autoresponder.updated" => Some("Saved an autoresponder"),
        "mail.boxtrapper.lists_saved" => Some("Saved the BoxTrapper sender lists"),
        "mail.boxtrapper.queue_action" => Some("Acted on the BoxTrapper queue"),
        "mail.boxtrapper.updated" => Some("Updated BoxTrapper settings"),
        "mail.caldav_carddav.updated" => Some("Updated calendar and contacts"),
        "mail.default_address.updated" => Some("Updated a default address"),
        "mail.delivery_report.logged" => Some("Logged a delivery report"),
        "mail.domain_forwarder.created" => Some("Created a domain forwarder"),
        "mail.domain_forwarder.deleted" => Some("Deleted a domain forwarder"),
        "mail.filter.created" => Some("Created a mail filter"),
        "mail.filter.deleted" => Some("Deleted a mail filter"),
        "mail.forwarder.created" => Some("Created a forwarder"),
        "mail.forwarder.deleted" => Some("Deleted a forwarder"),
        "mail.greylisting.saved" => Some("Saved greylisting domains"),
        "mail.import_csv" => Some("Imported mail from a «CSV»"),
        "mail.ips.updated" => Some("Updated mail addresses"),
        "mail.mailing_list.created" => Some("Created a mailing list"),
        "mail.mailing_list.deleted" => Some("Deleted a mailing list"),
        "mail.mailing_list.moderated" => Some("Decided held mailing list messages"),
        "mail.mailing_list.password_changed" => {
            Some("Changed a mailing list administrator password")
        }
        "mail.mailing_list.password_reset" => Some("Reset a mailing list administrator password"),
        "mail.mailing_list.policy_saved" => Some("Saved a mailing list posting policy"),
        "mail.mailing_lists.restarted" => Some("Restarted mailing list delivery"),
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
        "mail.spam_settings.updated" => Some("Updated spam settings"),
        "mailbox.deleted" => Some("Deleted a mailbox"),
        "monitoring.process_killer.run" => Some("Ran the background process killer on the host"),
        "panel.backups.created" => Some("Created a panel snapshot"),
        "panel.backups.deleted" => Some("Deleted a panel snapshot"),
        "panel.backups.restored" => Some("Restored a panel snapshot"),
        "panel.backups.uploaded" => Some("Uploaded a panel snapshot"),
        "panel.branding.favicon_removed" => Some("Removed the favicon"),
        "panel.branding.favicon_uploaded" => Some("Uploaded the favicon"),
        "panel.branding.logo_removed" => Some("Removed the panel logo"),
        "panel.branding.logo_uploaded" => Some("Uploaded the panel logo"),
        "panel.branding.updated" => Some("Updated branding"),
        "panel.languages.catalog_removed" => Some("Removed an uploaded translation catalog"),
        "panel.languages.catalog_uploaded" => Some("Uploaded a translation catalog"),
        "panel.languages.copied" => Some("Copied a locale"),
        "panel.languages.copy_removed" => Some("Deleted a locale copy"),
        "panel.languages.updated" => Some("Updated the offered languages"),
        "panel.settings.updated" => Some("Updated panel settings"),
        "plan.created" => Some("Created a plan"),
        "plan.deleted" => Some("Deleted a plan"),
        "plan.updated" => Some("Updated a plan"),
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
        "restore.completed" => Some("Finished a restore"),
        "security.lockout.cleared" => Some("Lifted a sign-in lock"),
        "security.sign_in_policy.updated" => Some("Saved the sign-in policy"),
        "security.ssh.key.change_requested" => Some("Requested an SSH key change"),
        "security.ssh.service" => Some("Started or stopped the SSH service"),
        "server.addon_service.config_updated" => {
            Some("Updated add-on service drop-in configuration")
        }
        "server.alerts.updated" => Some("Updated alert rules"),
        "server.announcement.archived" => Some("Archived an announcement"),
        "server.announcement.created" => Some("Published an announcement"),
        "server.announcement.updated" => Some("Updated an announcement"),
        "server.app_installer.install_requested" => {
            Some("Requested application installation onto a domain")
        }
        "server.app_installer.job_submitted" => Some("Submitted an application installer host job"),
        "server.app_installer.remove_requested" => {
            Some("Requested removal of an installed application")
        }
        "server.backup_run.failed" => Some("Backup run failed"),
        "server.benchmark.run" => Some("Requested a bounded server benchmark"),
        "server.config_as_code.applied" => Some("Imported configuration files"),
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
        "server.daemon_profile.updated" => Some("Changed the supervisor profile"),
        "server.daemon.action" => Some("Started, stopped or restarted a daemon"),
        "server.daemon.created" => Some("Added a supervised daemon"),
        "server.daemon.removed" => Some("Removed a supervised daemon"),
        "server.daemon.updated" => Some("Changed a supervised daemon"),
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
        "server.databases.phpmyadmin_access" => Some("Changed «phpMyAdmin» access"),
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
        "server.databases.settings_updated" => Some("Changed the «MariaDB» server settings"),
        "server.databases.tuning_applied" => Some("Applied «MariaDB» tuning drop-in configuration"),
        "server.databases.tuning_rolled_back" => {
            Some("Rolled back «MariaDB» tuning drop-in configuration")
        }
        "server.ddns_record.created" => Some("Added a dynamic DNS record"),
        "server.ddns_record.removed" => Some("Removed a dynamic DNS record"),
        "server.ddns_record.updated" => Some("Changed a dynamic DNS record"),
        "server.ddns.updated" => Some("Changed the dynamic DNS check"),
        "server.default_index.reset" => Some("Reset site index filename ordering"),
        "server.default_index.updated" => Some("Updated site index filename ordering"),
        "server.demo_mode.updated" => Some("Changed the demo mode accounts"),
        "server.distro_packages.change_requested" => {
            Some("Requested a reviewed distribution package change")
        }
        "server.distro_packages.job_submitted" => Some("Submitted a distribution package host job"),
        "server.dns_cleanup.done" => Some("Ran the DNS cleanup"),
        "server.dns-cluster.inbound_issued" => Some("Issued a DNS cluster token"),
        "server.dns-cluster.inbound_revoked" => Some("Revoked a DNS cluster token"),
        "server.dns-cluster.member_added" => Some("Added a DNS cluster member"),
        "server.dns-cluster.member_removed" => Some("Removed a DNS cluster member"),
        "server.dns-cluster.member_reset" => Some("Re-enabled a DNS cluster member"),
        "server.dns-cluster.member_updated" => Some("Changed a DNS cluster member"),
        "server.dns-cluster.settings_saved" => Some("Saved the DNS cluster settings"),
        "server.dns-cluster.synced" => Some("Synchronized DNS zones across the cluster"),
        "server.domain_forward.certificate" => Some("Issued the certificate of a domain forward"),
        "server.domain_forward.created" => Some("Added a domain forward"),
        "server.domain_forward.removed" => Some("Removed a domain forward"),
        "server.error_reporting.saved" => Some("Changed error reporting"),
        "server.error_reporting.tested" => Some("Sent an error reporting test event"),
        "server.fine_settings.updated" => Some("Updated fine settings"),
        "server.frp_client.updated" => Some("Changed the frp client"),
        "server.frp_server.updated" => Some("Changed the frp server"),
        "server.frp_tunnel.created" => Some("Added an frp tunnel"),
        "server.frp_tunnel.removed" => Some("Removed an frp tunnel"),
        "server.frp_tunnel.updated" => Some("Changed an frp tunnel"),
        "server.frp.installed" => Some("Installed frp"),
        "server.ftp-log.raw_downloaded" => Some("Downloaded a raw FTP log"),
        "server.ftp.settings_updated" => Some("Changed the FTP server settings"),
        "server.hook.called" => Some("A webhook was called"),
        "server.hook.created" => Some("Added a webhook"),
        "server.hook.deleted" => Some("Deleted a hook"),
        "server.hook.ran" => Some("Ran a lifecycle hook"),
        "server.hook.registered" => Some("Registered a hook"),
        "server.hook.removed" => Some("Removed a webhook"),
        "server.hook.reordered" => Some("Changed the hook order"),
        "server.hook.rotated" => Some("Issued a new webhook key"),
        "server.hook.updated" => Some("Enabled or disabled a hook"),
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
        "server.log_cleanup.ran" => Some("Cleaned up server logs"),
        "server.logs.raw.downloaded" => Some("Downloaded a raw web server log"),
        "server.mail_auth.queued" => Some("Started the DKIM and SPF job"),
        "server.mail_maintenance.repair_requested" => Some("Requested a mailbox permission repair"),
        "server.mail_policy.advanced_saved" => Some("Saved advanced Postfix options"),
        "server.mail_policy.backup_created" => Some("Created a mail configuration backup"),
        "server.mail_policy.country_saved" => Some("Saved the incoming mail country filter"),
        "server.mail_policy.greylist_saved" => Some("Saved greylisting domains"),
        "server.mail_policy.reset" => Some("Reset the mail configuration"),
        "server.mail_policy.restored" => Some("Restored a mail configuration backup"),
        "server.mail_policy.spamd_saved" => Some("Saved the spam filter startup options"),
        "server.mail_reports.limits_saved" => Some("Saved mail reporting limits"),
        "server.maintenance_schedule.saved" => Some("Saved the panel job schedule"),
        "server.metrics_export.saved" => Some("Changed the metrics endpoint"),
        "server.nginx_proxy.cache_disabled" => Some("Turned the response cache off for accounts"),
        "server.nginx_proxy.cache_enabled" => Some("Turned the response cache on for accounts"),
        "server.nginx_proxy.cache_purged" => Some("Purged the response cache of accounts"),
        "server.nginx_proxy.rule_added" => Some("Added a reverse proxy rule"),
        "server.nginx_proxy.rule_removed" => Some("Removed a reverse proxy rule"),
        "server.nodes.invited" => Some("Created a server link code"),
        "server.nodes.joined" => Some("Accepted a server link"),
        "server.nodes.link_failed" => Some("Failed to link a server"),
        "server.nodes.linked" => Some("Linked a server"),
        "server.nodes.pin_announced" => Some("Told linked servers about a renewed certificate"),
        "server.nodes.repinned" => Some("Pinned a new certificate of a linked server"),
        "server.nodes.unlinked" => Some("Unlinked a server"),
        "server.nodes.updated" => Some("Changed a linked server"),
        "server.nodes.verified" => Some("Verified a linked server"),
        "server.notification-templates.reset" => Some("Reset a notification template"),
        "server.notification-templates.saved" => Some("Saved a notification template"),
        "server.notification-templates.tested" => Some("Sent a test notification"),
        "server.notifications.tested" => Some("Sent a test notification"),
        "server.notifications.updated" => Some("Updated notification settings"),
        "server.notifications.webhook_key_created" => Some("Created a webhook signing key"),
        "server.one_click.deploy_requested" => Some("Requested one-click application deployment"),
        "server.one_click.job_submitted" => Some("Submitted a one-click deployment host job"),
        "server.openlitespeed.config_applied" => Some("Applied «OpenLiteSpeed» configuration"),
        "server.openlitespeed.config_rolled_back" => {
            Some("Rolled back «OpenLiteSpeed» configuration")
        }
        "server.openlitespeed.service_action" => Some("Controlled the «OpenLiteSpeed» service"),
        "server.panel_access.binding_applied" => Some("Moved the panel address"),
        "server.panel_access.binding_confirmed" => Some("Kept the new panel address"),
        "server.panel_access.binding_reverted" => Some("Went back to the previous panel address"),
        "server.panel_access.gate_saved" => Some("Saved the panel access rules"),
        "server.panel_access.reset" => Some("Reset panel access from the server shell"),
        "server.panel_access.service_requested" => Some("Reloaded or restarted the panel service"),
        "server.panel_tls.saved" => Some("Saved the panel TLS policy"),
        "server.php_guardian.updated" => Some("Changed the PHP-FPM guardian"),
        "server.php.domain.changed" => Some("Changed the PHP settings of a domain"),
        "server.php.ini.updated" => Some("Updated server PHP INI overrides"),
        "server.plugin.deleted" => Some("Deleted a plugin"),
        "server.plugin.installed" => Some("Installed a plugin package"),
        "server.process.kill_user" => Some("Killed all processes of an account"),
        "server.process.kill_user_requested" => {
            Some("Requested killing all processes of an account")
        }
        "server.process.signal" => Some("Signalled a process"),
        "server.process.signal_requested" => Some("Requested a process signal"),
        "server.quota_init" => Some("Initialized quotas"),
        "server.ram_disk.created" => Some("Mounted a RAM disk"),
        "server.ram_disk.removed" => Some("Removed a RAM disk"),
        "server.remote_service_ips.saved" => Some("Saved remote service IPs"),
        "server.resolvers.saved" => Some("Saved the server resolvers"),
        "server.roles.saved" => Some("Changed the server roles"),
        "server.root_password.change_requested" => Some("Requested a root password change"),
        "server.root_password.changed" => Some("Changed the root password"),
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
        "server.sec.smtp-restrictions.saved" => Some("Saved outbound SMTP restrictions"),
        "server.sec.ssh_autoban.unban" => Some("Unbanned an SSH address"),
        "server.sec.ssh_autoban.updated" => Some("Updated the SSH auto-ban rule"),
        "server.sec.traceroute.saved" => Some("Saved traceroute access"),
        "server.sec.waf-rules.deployed" => Some("Deployed custom firewall rules"),
        "server.sec.waf-rules.discarded" => Some("Discarded staged firewall rules"),
        "server.sec.waf-rules.saved" => Some("Saved custom firewall rules"),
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
        "server.services.pear" => Some("Changed a PEAR package"),
        "server.services.pear_change" => Some("Changed a PEAR package"),
        "server.services.process_killer" => Some("Ran the background process killer"),
        "server.services.process_killer_run" => Some("Ran the background process killer"),
        "server.services.read" => Some("Read a services observation"),
        "server.settings.updated" => Some("Updated server settings"),
        "server.settings.web_refused" => {
            Some("Kept the previous web server directives after a failed test")
        }
        "server.site_software.artifact_stored" => Some("Stored a signed application release"),
        "server.site_software.catalog_imported" => Some("Imported a signed application catalog"),
        "server.site_software.instance_job_submitted" => {
            Some("Submitted a job for an installed application")
        }
        "server.site_software.updated" => Some("Changed the offered site software"),
        "server.skeleton.removed" => Some("Removed a skeleton file"),
        "server.skeleton.saved" => Some("Saved a skeleton file"),
        "server.source_build.rebuild" => {
            Some("Rebuilt a source-built module after a package update")
        }
        "server.ssh.jail.updated" => Some("Changed the login shell isolation"),
        "server.ssh.login_alarm" => Some("Changed the SSH login alarm"),
        "server.ssh.settings.refused" => Some("SSH sign-in settings were refused"),
        "server.ssh.settings.updated" => Some("Changed the SSH sign-in settings"),
        "server.support.bundle_downloaded" => Some("Downloaded a support bundle"),
        "server.swap.changed" => Some("Changed the swap file"),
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
        "server.timezone.changed" => Some("Changed the server time zone"),
        "server.trigger.created" => Some("Added an event trigger"),
        "server.trigger.removed" => Some("Removed an event trigger"),
        "server.trigger.updated" => Some("Changed an event trigger"),
        "server.trusted_proxies.applied" => Some("Activated the trusted proxy policy"),
        "server.trusted_proxies.saved" => Some("Saved the trusted proxy policy"),
        "server.update_preferences.saved" => Some("Saved the update preferences"),
        "server.upgrade.packages" => Some("Requested the packages of the installed release"),
        "server.upgrade.preflight" => Some("Ran upgrade preflight"),
        "server.upgrade.read" => Some("Read upgrade status"),
        "server.upgrade.start" => Some("Requested an upgrade"),
        "server.users_email.sent" => Some("Emailed all users"),
        "server.watchdog.updated" => Some("Changed the service watchdog"),
        "server.web_stack.applied" => Some("Applied server web stack profile and limits"),
        "server.web_stats.process_requested" => Some("Started a web statistics run for an account"),
        "server.web_stats.reseller_locks_saved" => {
            Some("Updated the statistics engine locks of a reseller")
        }
        "server.web_stats.saved" => Some("Updated the web statistics configuration"),
        "server.web_template.reverted" => Some("Restored a shipped web template"),
        "server.web_template.saved" => Some("Saved a web template"),
        "service_user.created" => Some("Created service user"),
        "service_user.deleted" => Some("Deleted service user"),
        "service_user.updated" => Some("Updated service user"),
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
        "transfer.session.deleted" => Some("Removed a cancelled transfer session"),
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
        "webmail.attachment.downloaded" => Some("Downloaded an attachment"),
        "webmail.boxtrapper.lists_saved" => Some("Saved the BoxTrapper sender lists from webmail"),
        "webmail.boxtrapper.queue_action" => Some("Acted on the BoxTrapper queue from webmail"),
        "webmail.boxtrapper.updated" => Some("Updated BoxTrapper settings from webmail"),
        "webmail.calendar.share_revoked" => Some("Revoked a calendar share"),
        "webmail.calendar.shared" => Some("Shared a calendar"),
        "webmail.contact.metadata_written" => Some("Saved contact details"),
        "webmail.draft.saved" => Some("Saved a draft"),
        "webmail.identity.created" => Some("Created a mail identity"),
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
        "webmail.message.sent" => Some("Sent a message"),
        "webmail.password_changed" => Some("Changed own mailbox password"),
        "webmail.search_index.rebuild_requested" => Some("Requested a search index rebuild"),
        "webmail.spam_preferences.updated" => Some("Saved own mailbox spam preferences"),
        "webmail.spam_report" => Some("Reported a message as spam or not spam"),
        "webmail.vacation.updated" => Some("Updated a vacation reply"),
        "whmcs.provision.change_package" => Some("«WHMCS» changed an account package"),
        "whmcs.provision.create" => Some("«WHMCS» created an account"),
        "whmcs.provision.refused" => Some("Refused a «WHMCS» call"),
        "whmcs.provision.suspend" => Some("«WHMCS» suspended an account"),
        "whmcs.provision.terminate" => Some("«WHMCS» terminated an account"),
        "whmcs.provision.test" => Some("«WHMCS» tested the connection"),
        "whmcs.provision.unsuspend" => Some("«WHMCS» unsuspended an account"),
        "whmcs.settings.updated" => Some("Updated «WHMCS» settings"),
        "whmcs.token.rotated" => Some("Created a new «WHMCS» API token"),
        _ => None,
    }
}

fn escape_html(s: &str) -> String {
    if s.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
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

fn opaque_id_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^(?:[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}|mbx[0-9a-f]{8,})$")
            .expect("valid opaque id regex")
    })
}

pub fn audit_actor_label(actor: &str) -> String {
    let value = actor.trim();
    let body = if value.len() >= 5 && value[..5].eq_ignore_ascii_case("user:") {
        &value[5..]
    } else {
        value
    };
    if opaque_id_re().is_match(body) {
        String::new()
    } else {
        value.to_string()
    }
}

pub fn audit_target_label(target: &str, locale: Locale) -> String {
    let value = target.trim();
    if value.is_empty() {
        return String::new();
    }
    if let Some(gen_digits) = value.strip_prefix("generation:")
        && !gen_digits.is_empty()
        && gen_digits.bytes().all(|b| b.is_ascii_digit())
    {
        let mut values = BTreeMap::new();
        values.insert(
            "generation".to_string(),
            MessageValue::Str(gen_digits.to_string()),
        );
        return translator(locale).t_with("Generation {generation}", &values);
    }
    static PREFIXED_RE: OnceLock<Regex> = OnceLock::new();
    let prefixed_re = PREFIXED_RE.get_or_init(|| {
        Regex::new(r"(?i)^(principal|service-user|account|mailbox|mbx):(.+)$")
            .expect("valid target prefix re")
    });
    if let Some(caps) = prefixed_re.captures(value) {
        let prefix = &caps[1];
        let body = caps[2].trim();
        let body_lower_mbx = body.len() >= 4
            && body[..3].eq_ignore_ascii_case("mbx")
            && body.as_bytes()[3].is_ascii_hexdigit();
        if body.is_empty() || opaque_id_re().is_match(body) || body_lower_mbx {
            return String::new();
        }
        if prefix.eq_ignore_ascii_case("mbx") {
            return if body.contains('@') {
                body.to_string()
            } else {
                String::new()
            };
        }
        return body.to_string();
    }
    let lower_mbx = value.len() >= 4
        && value[..3].eq_ignore_ascii_case("mbx")
        && value.as_bytes()[3].is_ascii_hexdigit();
    if opaque_id_re().is_match(value) || lower_mbx {
        String::new()
    } else {
        value.to_string()
    }
}

pub fn audit_outcome_label(action: &str, outcome: &str, locale: Locale) -> String {
    let t = translator(locale);
    if outcome == "denied" {
        return t.t(&msgctxt("audit", "Denied"));
    }
    if outcome != "ok" {
        return t.t(&msgctxt("audit", "Failed"));
    }
    if action == "auth.login" {
        return t.t(&msgctxt("audit", "Signed in"));
    }
    if action == "auth.logout" {
        return t.t(&msgctxt("audit", "Done"));
    }
    t.t("Applied")
}

pub fn audit_action_html(
    action: &str,
    locale: Locale,
    actor: Option<&str>,
    detail: Option<&BTreeMap<String, Value>>,
) -> String {
    let label = audit_action_label(action, locale, actor, detail);
    if locale.dir() == LocaleDirection::Rtl {
        if label.contains('«') {
            static GUILLEMET_RE: OnceLock<Regex> = OnceLock::new();
            let re =
                GUILLEMET_RE.get_or_init(|| Regex::new(r"«([^»]*)»").expect("valid guillemet re"));
            let mut out = String::with_capacity(label.len() + 32);
            let mut last = 0;
            for caps in re.captures_iter(&label) {
                let m = caps.get(0).expect("full match");
                out.push_str(&escape_html(&label[last..m.start()]));
                out.push_str("<bdi dir=\"ltr\">");
                out.push_str(&escape_html(&caps[1]));
                out.push_str("</bdi>");
                last = m.end();
            }
            out.push_str(&escape_html(&label[last..]));
            return out;
        }
        if label.contains("(uid ") {
            static UID_RE: OnceLock<Regex> = OnceLock::new();
            let re = UID_RE.get_or_init(|| Regex::new(r"\(uid \d+\)").expect("valid uid re"));
            let mut out = String::with_capacity(label.len() + 32);
            let mut last = 0;
            for m in re.find_iter(&label) {
                out.push_str(&escape_html(&label[last..m.start()]));
                out.push_str("<bdi dir=\"ltr\">");
                out.push_str(&escape_html(m.as_str()));
                out.push_str("</bdi>");
                last = m.end();
            }
            out.push_str(&escape_html(&label[last..]));
            return out;
        }
    }
    escape_html(&label)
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

pub fn audit_actor(principal: &Principal) -> Result<String> {
    let (kind, username) = match principal {
        Principal::Root { username, .. } => ("root", username.as_str()),
        Principal::Reseller { username, .. } => ("reseller", username.as_str()),
        Principal::User { username, .. } => ("user", username.as_str()),
    };
    if username.is_empty() {
        return Err(XpanelError::new(
            ErrorCode::Validation,
            "audit actor must be a root, reseller or user principal",
        ));
    }
    Ok(clean_string(&format!("{kind}:{username}"), 128))
}

pub fn validate_audit_action(action: &str) -> Result<()> {
    static ACTION_RE: OnceLock<Regex> = OnceLock::new();
    let re = ACTION_RE
        .get_or_init(|| Regex::new(r"^[a-z][a-z0-9_.:-]{0,127}$").expect("valid action re"));
    if !re.is_match(action) {
        return Err(XpanelError::new(
            ErrorCode::Validation,
            "audit action must look like \"account.create\"",
        ));
    }
    Ok(())
}

pub fn clean_audit_target(target: &str) -> String {
    clean_value(target, 512)
}

pub fn validate_audit_id(id: &str) -> Result<String> {
    if id.is_empty() || id.chars().count() > 128 || has_control_chars(id) {
        return Err(XpanelError::new(
            ErrorCode::Validation,
            "audit id must be 1-128 printable characters",
        ));
    }
    Ok(id.to_string())
}

pub fn audit_label_count() -> usize {
    723
}

pub fn audit_labels_map(locale: Locale) -> HashMap<&'static str, String> {
    let t = translator(locale);
    let mut map = HashMap::with_capacity(723);
    map.insert(
        "account.announcement.dismissed",
        t.t("Dismissed an announcement"),
    );
    map.insert(
        "account.application.recovered",
        t.t("Recovered an application change"),
    );
    map.insert(
        "account.bandwidth_limit_lifted",
        t.t("Lifted the bandwidth limit page for an account"),
    );
    map.insert(
        "account.bandwidth_limited",
        t.t("Served the bandwidth limit page for an account over its monthly limit"),
    );
    map.insert(
        "account.bandwidth_relief.configuration_failed",
        t.t("Bandwidth relief failed on the host"),
    );
    map.insert(
        "account.bandwidth.relieved",
        t.t("Relieved an account from its bandwidth limit until 00:00 UTC"),
    );
    map.insert(
        "account.bandwidth.reset",
        t.t("Reset a custom bandwidth limit to the package value"),
    );
    map.insert("account.contact.updated", t.t("Updated an account contact"));
    map.insert(
        "account.create.configuration_failed",
        t.t("Account creation failed on the host"),
    );
    map.insert(
        "account.cron.mailto_cleared",
        t.t("Cleared the cron notification address"),
    );
    map.insert(
        "account.cron.mailto_updated",
        t.t("Updated the cron notification address"),
    );
    map.insert(
        "account.database.charset_updated",
        t.t("Updated database character set and collation"),
    );
    map.insert("account.desired.created", t.t("Requested an account"));
    map.insert("account.desired.suspended", t.t("Requested a suspension"));
    map.insert(
        "account.desired.unsuspended",
        t.t("Requested an unsuspension"),
    );
    map.insert(
        "account.desired.updated",
        t.t("Requested an account update"),
    );
    map.insert(
        "account.directory_privacy.saved",
        t.t("Saved directory privacy"),
    );
    map.insert(
        "account.domain.force_https_updated",
        t.t("Updated Force HTTPS redirect for a domain"),
    );
    map.insert(
        "account.domain.primary_renamed",
        t.t("Renamed the account primary domain"),
    );
    map.insert(
        "account.domain.redirect_updated",
        t.t("Updated domain HTTP redirect rules"),
    );
    map.insert(
        "account.edge_cache.disabled",
        t.t("Turned the website response cache off"),
    );
    map.insert(
        "account.edge_cache.enabled",
        t.t("Turned the website response cache on"),
    );
    map.insert(
        "account.edge_cache.purged",
        t.t("Purged the website response cache"),
    );
    map.insert(
        "account.email.connect_devices_sent",
        t.t("Sent mail client setup instructions for a mailbox"),
    );
    map.insert(
        "account.enhancement.assigned",
        t.t("Assigned an account enhancement"),
    );
    map.insert(
        "account.enhancement.unassigned",
        t.t("Removed an account enhancement"),
    );
    map.insert("account.git.checkout", t.t("Changed a repository branch"));
    map.insert("account.git.clone", t.t("Cloned an account repository"));
    map.insert("account.git.deploy", t.t("Deployed an account Git commit"));
    map.insert("account.git.init", t.t("Initialized an account repository"));
    map.insert("account.git.pull", t.t("Requested a repository update"));
    map.insert(
        "account.git.remove",
        t.t("Removed a repository registration"),
    );
    map.insert(
        "account.git.rollback",
        t.t("Rolled back an account Git deployment"),
    );
    map.insert(
        "account.git.webhook",
        t.t("Triggered an account Git deployment via webhook"),
    );
    map.insert(
        "account.git.webhook-rotate",
        t.t("Rotated a Git deployment webhook secret"),
    );
    map.insert("account.images.convert", t.t("Converted images"));
    map.insert("account.images.scale", t.t("Resized an image"));
    map.insert("account.images.thumbnail", t.t("Made thumbnails"));
    map.insert(
        "account.ip_blocker.added",
        t.t("Blocked addresses for the account websites"),
    );
    map.insert(
        "account.ip_blocker.removed",
        t.t("Removed a blocked address"),
    );
    map.insert("account.ip.changed", t.t("Changed a site's IP address"));
    map.insert(
        "account.ipv6.assigned",
        t.t("Assigned an IPv6 address to an account"),
    );
    map.insert(
        "account.leech_protection.removed",
        t.t("Removed a login limit from a protected folder"),
    );
    map.insert(
        "account.leech_protection.saved",
        t.t("Saved a login limit for a protected folder"),
    );
    map.insert(
        "account.leech_protection.triggered",
        t.t("A protected folder user passed the login limit"),
    );
    map.insert(
        "account.limits.configuration_failed",
        t.t("Account limit change failed on the host"),
    );
    map.insert(
        "account.limits.updated",
        t.t("Changed the limits of an account"),
    );
    map.insert(
        "account.logs.settings.updated",
        t.t("Saved raw access log archive settings"),
    );
    map.insert("account.owner_changed", t.t("Changed an account owner"));
    map.insert(
        "account.packages.reinstall",
        t.t("Reinstalled a PEAR package"),
    );
    map.insert("account.packages.update", t.t("Updated a PEAR package"));
    map.insert(
        "account.password_change.cleared",
        t.t("Cleared a required password change"),
    );
    map.insert(
        "account.password_change.forced",
        t.t("Required a password change"),
    );
    map.insert(
        "account.password.changed",
        t.t("Changed an account password"),
    );
    map.insert(
        "account.perl-modules.install",
        t.t("Installed a Perl module"),
    );
    map.insert(
        "account.perl-modules.reinstall",
        t.t("Reinstalled a Perl module"),
    );
    map.insert(
        "account.perl-modules.uninstall",
        t.t("Removed a Perl module"),
    );
    map.insert("account.pgp.delete", t.t("Removed account OpenPGP keys"));
    map.insert(
        "account.pgp.generate",
        t.t("Generated account OpenPGP keys"),
    );
    map.insert("account.pgp.import", t.t("Imported account OpenPGP keys"));
    map.insert(
        "account.php.ini.updated",
        t.t("Updated domain PHP INI overrides"),
    );
    map.insert("account.plan_changed", t.t("Changed an account plan"));
    map.insert(
        "account.provision.host_recovery_attested",
        t.t("Attested recovery of an interrupted account provisioning"),
    );
    map.insert("account.provisioned", t.t("Provisioned an account"));
    map.insert(
        "account.proxy_project.created",
        t.t("Created a standalone proxy project"),
    );
    map.insert(
        "account.proxy_project.deleted",
        t.t("Deleted a standalone proxy project"),
    );
    map.insert(
        "account.proxy_project.rule_added",
        t.t("Added a proxy project routing rule"),
    );
    map.insert(
        "account.proxy_project.rule_removed",
        t.t("Removed a proxy project routing rule"),
    );
    map.insert(
        "account.proxy_project.updated",
        t.t("Updated a standalone proxy project"),
    );
    map.insert(
        "account.proxy_rule.added",
        t.t("Added a path-scoped site proxy rule"),
    );
    map.insert(
        "account.proxy_rule.removed",
        t.t("Removed a path-scoped site proxy rule"),
    );
    map.insert(
        "account.proxy_rule.updated",
        t.t("Updated a path-scoped site proxy rule"),
    );
    map.insert(
        "account.rearrange.recovered",
        t.t("Settled an interrupted account move"),
    );
    map.insert(
        "account.rearrange.started",
        t.t("Started moving an account to another home"),
    );
    map.insert(
        "account.runtime.compression.save",
        t.t("Changed site compression"),
    );
    map.insert(
        "account.runtime.project.save",
        t.t("Saved a Go or Java project"),
    );
    map.insert(
        "account.runtime.pyenv.create",
        t.t("Created a Python environment"),
    );
    map.insert(
        "account.runtime.pyenv.remove",
        t.t("Removed a Python environment"),
    );
    map.insert(
        "account.runtime.webapp.configure",
        t.t("Configured a web app"),
    );
    map.insert("account.runtime.webapp.deploy", t.t("Deployed a web app"));
    map.insert(
        "account.runtime.webapp.mode",
        t.t("Changed a web app run mode"),
    );
    map.insert(
        "account.runtime.webapp.redeploy",
        t.t("Redeployed a web app"),
    );
    map.insert("account.runtime.webapp.stage", t.t("Staged a web app"));
    map.insert(
        "account.skeleton.copied",
        t.t("Copied the skeleton into a new account"),
    );
    map.insert(
        "account.suspend.configuration_failed",
        t.t("Account suspension failed on the host"),
    );
    map.insert("account.suspended", t.t("Suspended an account"));
    map.insert("account.terminated", t.t("Terminated an account"));
    map.insert(
        "account.unsuspend.configuration_failed",
        t.t("Account unsuspension failed on the host"),
    );
    map.insert("account.unsuspended", t.t("Unsuspended an account"));
    map.insert(
        "account.update.configuration_failed",
        t.t("Account update failed on the host"),
    );
    map.insert(
        "account.web_stats.metrics_saved",
        t.t("Updated the web statistics engines of a site"),
    );
    map.insert("account.website-backup.create", t.t("Backed up a website"));
    map.insert(
        "account.website-backup.extract",
        t.t("Extracted a website backup"),
    );
    map.insert(
        "account.website-backup.restore",
        t.t("Restored a website backup"),
    );
    map.insert(
        "accounts.repair_submitted",
        t.t("Started an account repair"),
    );
    map.insert(
        "admin.preferences.updated",
        t.t("Updated own display preferences"),
    );
    map.insert("agent.access_denied", t.t("Denied agent access"));
    map.insert("agent.internal_error", t.t("Recorded an agent error"));
    map.insert(
        "agent.peer_denied",
        t.t("Agent refused a request from an unauthorized local user"),
    );
    map.insert("api.call", t.t("Called the API with a token"));
    map.insert("api.internal_error", t.t("Recorded an internal error"));
    map.insert("app.installed", t.t("Installed an application"));
    map.insert("app.staging.cloned", t.t("Cloned a staging site"));
    map.insert("app.staging.pushed", t.t("Pushed a staging site"));
    map.insert(
        "auth.2fa_disabled",
        t.t("Disabled two-factor authentication"),
    );
    map.insert("auth.2fa_enabled", t.t("Enabled two-factor authentication"));
    map.insert("auth.api_token.created", t.t("Created an API token"));
    map.insert("auth.api_token.revoked", t.t("Revoked an API token"));
    map.insert("auth.csrf_rejected", t.t("Rejected a forged request"));
    map.insert("auth.external_failed", t.t("Refused an external sign-in"));
    map.insert(
        "auth.external_identity_linked",
        t.t("Linked an external identity"),
    );
    map.insert(
        "auth.external_identity_unlinked",
        t.t("Unlinked an external identity"),
    );
    map.insert(
        "auth.external_not_linked",
        t.t("Refused an unlinked external identity"),
    );
    map.insert(
        "auth.external_verified",
        t.t("Verified an external sign-in"),
    );
    map.insert(
        "auth.identity_authority_restored",
        t.t("Restored the identity authority"),
    );
    map.insert("auth.lockout", t.t("Locked sign-in"));
    map.insert("auth.login", t.t("audit-labels\u{0004}Signed in"));
    map.insert(
        "auth.login_denied_address",
        t.t("Refused a sign-in from a denied address"),
    );
    map.insert(
        "auth.login_denied_suspended",
        t.t("Refused a suspended sign-in"),
    );
    map.insert("auth.login_failed", t.t("Failed sign-in"));
    map.insert("auth.login_locked", t.t("Refused a locked sign-in"));
    map.insert("auth.logout", t.t("audit-labels\u{0004}Signed out"));
    map.insert(
        "auth.mfa_seal_key_loss_recovered",
        t.t("Recovered a lost two-factor seal"),
    );
    map.insert(
        "auth.mfa_seal_key_rotated",
        t.t("Rotated the two-factor seal key"),
    );
    map.insert("auth.origin_rejected", t.t("Rejected the request origin"));
    map.insert("auth.password_changed", t.t("Changed a password"));
    map.insert("auth.password_reset", t.t("Reset a password"));
    map.insert(
        "auth.personal-preferences.updated",
        t.t("Changed personal preferences"),
    );
    map.insert(
        "auth.reauthentication_failed",
        t.t("Failed password confirmation"),
    );
    map.insert("auth.root_initialized", t.t("Initialized the root account"));
    map.insert(
        "auth.security_questions_answered",
        t.t("Answered the security questions"),
    );
    map.insert(
        "auth.security_questions_failed",
        t.t("Gave wrong security answers"),
    );
    map.insert(
        "auth.security_questions_updated",
        t.t("Updated the security questions"),
    );
    map.insert("auth.session_revoked", t.t("Revoked a session"));
    map.insert(
        "auth.sessions_revoked_others",
        t.t("Revoked other sessions"),
    );
    map.insert(
        "auth.verified_address_added",
        t.t("Added a verified address"),
    );
    map.insert(
        "auth.verified_address_removed",
        t.t("Removed a verified address"),
    );
    map.insert(
        "backup.account.completed",
        t.t("Finished an account backup"),
    );
    map.insert(
        "backup.destination.activate",
        t.t("Activated a verified backup destination"),
    );
    map.insert(
        "backup.destination.created",
        t.t("Created a backup destination"),
    );
    map.insert(
        "backup.destination.revoke",
        t.t("Revoked backup destination activation"),
    );
    map.insert(
        "backup.destination.test",
        t.t("Tested a backup destination"),
    );
    map.insert("backup.schedule.updated", t.t("Updated a backup schedule"));
    map.insert("backup.snapshot.created", t.t("Created a backup snapshot"));
    map.insert(
        "certificate.candidate_written",
        t.t("Saved a certificate candidate"),
    );
    map.insert("certificate.issued", t.t("Issued a certificate"));
    map.insert("cli.reindex", t.t("Rebuilt the index"));
    map.insert(
        "cluster.config.applied",
        t.t("Applied configuration pushed by the master"),
    );
    map.insert(
        "cluster.config.rolled_back",
        t.t("Rolled back configuration pushed by the master"),
    );
    map.insert(
        "cluster.members.saved",
        t.t("Saved the configuration cluster members"),
    );
    map.insert("cluster.node.added", t.t("Added a cluster node"));
    map.insert(
        "cluster.push.applied",
        t.t("Pushed configuration to a member"),
    );
    map.insert(
        "cluster.push.failed",
        t.t("Failed to push configuration to a member"),
    );
    map.insert(
        "cluster.push.rolled_back",
        t.t("Rolled back configuration on a member"),
    );
    map.insert("cluster.push.started", t.t("Started a configuration push"));
    map.insert(
        "cluster.version.created",
        t.t("Created a configuration version"),
    );
    map.insert(
        "composer.dependencies.requested",
        t.t("Requested a Composer run"),
    );
    map.insert(
        "configuration.health.repair.requested",
        t.t("Requested a managed configuration repair"),
    );
    map.insert(
        "configuration.health.repair.verified",
        t.t("Verified a managed configuration repair"),
    );
    map.insert("cpanel.import.completed", t.t("Finished a «cPanel» import"));
    map.insert("cron.host_run_requested", t.t("Requested a cron job run"));
    map.insert("database_user.created", t.t("Created a database user"));
    map.insert("database_user.deleted", t.t("Deleted a database user"));
    map.insert(
        "database_user.password_changed",
        t.t("Changed a database user password"),
    );
    map.insert(
        "database_user.postgresql.created",
        t.t("Created a «PostgreSQL» user"),
    );
    map.insert(
        "database_user.postgresql.deleted",
        t.t("Deleted a database user"),
    );
    map.insert(
        "database_user.postgresql.password_changed",
        t.t("Changed a password"),
    );
    map.insert("database.created", t.t("Created a database"));
    map.insert("database.exported", t.t("Exported a database"));
    map.insert("database.imported", t.t("Imported a database dump"));
    map.insert("database.maintenance.check", t.t("Checked a database"));
    map.insert("database.maintenance.optimize", t.t("Optimized a database"));
    map.insert("database.maintenance.repair", t.t("Repaired a database"));
    map.insert("database.phpmyadmin.sign_on", t.t("Opened phpMyAdmin"));
    map.insert(
        "database.phpmyadmin.sign_on_failed",
        t.t("Opening phpMyAdmin failed"),
    );
    map.insert("database.phppgadmin.sign_on", t.t("Opened phpPgAdmin"));
    map.insert(
        "database.phppgadmin.sign_on_failed",
        t.t("Opening phpPgAdmin failed"),
    );
    map.insert(
        "database.postgresql.created",
        t.t("Created a «PostgreSQL» database"),
    );
    map.insert("database.postgresql.purged", t.t("Purged a database"));
    map.insert("database.postgresql.restored", t.t("Restored a database"));
    map.insert(
        "database.postgresql.trashed",
        t.t("Moved a database to trash"),
    );
    map.insert("database.purged", t.t("Purged a database"));
    map.insert(
        "database.quota.locked",
        t.t("Blocked writes to a database over its limit"),
    );
    map.insert(
        "database.quota.unlocked",
        t.t("Restored writes to a database under its limit"),
    );
    map.insert(
        "database.remote_access.add",
        t.t("Added a remote database host"),
    );
    map.insert(
        "database.remote_access.edit",
        t.t("Edited a remote database host"),
    );
    map.insert(
        "database.remote_access.remove",
        t.t("Removed a remote database host"),
    );
    map.insert(
        "database.remote_hosts.updated",
        t.t("Updated remote database hosts"),
    );
    map.insert("database.renamed", t.t("Renamed a database"));
    map.insert("database.restored", t.t("Restored a database"));
    map.insert("database.trashed", t.t("Moved a database to trash"));
    map.insert(
        "developer.explorer.read",
        t.t("Read an approved API operation"),
    );
    map.insert("developer.shell.call", t.t("Ran an API shell call"));
    map.insert("dns.cleanup", t.t("Cleaned «DNS» records"));
    map.insert(
        "dns.cluster.copy_refused",
        t.t("A zone copy from a cluster member was refused"),
    );
    map.insert(
        "dns.cluster.copy_removed",
        t.t("A cluster member removed a zone copy"),
    );
    map.insert(
        "dns.cluster.copy_written",
        t.t("A cluster member wrote a zone copy"),
    );
    map.insert(
        "dns.cluster.member_disabled",
        t.t("A DNS cluster member was disabled after repeated failures"),
    );
    map.insert("dns.cluster.updated", t.t("Updated the «DNS» cluster"));
    map.insert("dns.dnssec.add_key", t.t("Added a DNSSEC key"));
    map.insert("dns.dnssec.disable", t.t("Turned off DNSSEC for a zone"));
    map.insert("dns.dnssec.enable", t.t("Turned on DNSSEC for a zone"));
    map.insert("dns.dnssec.key_activate", t.t("Activated a DNSSEC key"));
    map.insert("dns.dnssec.key_deactivate", t.t("Deactivated a DNSSEC key"));
    map.insert("dns.dnssec.key_publish", t.t("Published a DNSSEC key"));
    map.insert("dns.dnssec.key_remove", t.t("Removed a DNSSEC key"));
    map.insert("dns.dnssec.key_unpublish", t.t("Unpublished a DNSSEC key"));
    map.insert(
        "dns.dnssec.nsec",
        t.t("Changed the DNSSEC denial of existence"),
    );
    map.insert(
        "dns.dnssec.rollover_finish",
        t.t("Finished a DNSSEC key rollover"),
    );
    map.insert(
        "dns.dnssec.rollover_start",
        t.t("Started a DNSSEC key rollover"),
    );
    map.insert(
        "dns.dynamic.created",
        t.t("Created a Dynamic DNS credential"),
    );
    map.insert(
        "dns.dynamic.deleted",
        t.t("Removed a Dynamic DNS credential"),
    );
    map.insert(
        "dns.dynamic.rotated",
        t.t("Rotated a Dynamic DNS credential"),
    );
    map.insert("dns.dynamic.updated", t.t("Updated a Dynamic DNS record"));
    map.insert(
        "dns.email_auth.batch_provisioned",
        t.t("Provisioned email authentication"),
    );
    map.insert("dns.template.applied", t.t("Applied a «DNS» template"));
    map.insert("dns.tools.check_submitted", t.t("Queued «DNS» zone checks"));
    map.insert("dns.zone.deleted", t.t("Deleted a «DNS» zone"));
    map.insert("dns.zone.saved", t.t("Saved a «DNS» zone"));
    map.insert("domain.created", t.t("Created a domain"));
    map.insert(
        "domain.custom_config.deleted",
        t.t("Deleted domain configuration"),
    );
    map.insert(
        "domain.custom_config.rollback",
        t.t("Rolled back domain configuration"),
    );
    map.insert(
        "domain.custom_config.updated",
        t.t("Updated domain configuration"),
    );
    map.insert("domain.deleted", t.t("Deleted a domain"));
    map.insert(
        "domain.site_publisher.publish",
        t.t("Published a site template"),
    );
    map.insert(
        "domain.site_publisher.rollback",
        t.t("Restored previous site index files"),
    );
    map.insert("domain.site_started", t.t("Started a site"));
    map.insert("domain.site_stopped", t.t("Stopped a site"));
    map.insert("domain.updated", t.t("Updated a domain"));
    map.insert(
        "email.disk_usage.cleanup",
        t.t("Deleted messages with Email Disk Usage"),
    );
    map.insert("feature_list.created", t.t("Created a feature list"));
    map.insert("file_share.link_created", t.t("Created a file share link"));
    map.insert("file_share.link_revoked", t.t("Revoked a file share link"));
    map.insert(
        "file_share.link_used",
        t.t("Downloaded a file through a share link"),
    );
    map.insert("file.chmod", t.t("Changed file permissions"));
    map.insert("file.compress", t.t("Compressed a file or folder"));
    map.insert("file.copy", t.t("Copied a file"));
    map.insert("file.empty_trash", t.t("Emptied the trash"));
    map.insert("file.extract", t.t("Extracted an archive"));
    map.insert("file.mkdir", t.t("Created a directory"));
    map.insert("file.move", t.t("Moved or renamed a file"));
    map.insert(
        "file.purge_trash",
        t.t("Permanently deleted a trashed file"),
    );
    map.insert("file.restore", t.t("Restored a file"));
    map.insert("file.trash", t.t("Moved a file to trash"));
    map.insert("file.write", t.t("Wrote a file"));
    map.insert(
        "firewall.policy.updated",
        t.t("Changed the firewall switch or ping response"),
    );
    map.insert("firewall.rule.created", t.t("Created a firewall rule"));
    map.insert("ftp.anonymous.updated", t.t("Changed Anonymous FTP"));
    map.insert("ftp.session.disconnected", t.t("Disconnected FTP sessions"));
    map.insert(
        "generation.restore_requested",
        t.t("Requested a configuration restore"),
    );
    map.insert("git.repo.created", t.t("Created a «Git» repository"));
    map.insert("git.repo.deployed", t.t("Deployed a «Git» repository"));
    map.insert(
        "handoff.consumed",
        t.t("Opened a panel with a one-time sign-in"),
    );
    map.insert("handoff.issued", t.t("Issued a one-time panel sign-in"));
    map.insert("handoff.refused", t.t("Refused a one-time panel sign-in"));
    map.insert("host.databases.check", t.t("Checked database tables"));
    map.insert(
        "host.databases.check_requested",
        t.t("Requested a database table check"),
    );
    map.insert(
        "host.databases.postgresql_password",
        t.t("Changed the «PostgreSQL» superuser password"),
    );
    map.insert(
        "host.databases.postgresql_password_requested",
        t.t("Requested a «PostgreSQL» superuser password change"),
    );
    map.insert("host.databases.repair", t.t("Repaired database tables"));
    map.insert(
        "host.databases.repair_requested",
        t.t("Requested a database table repair"),
    );
    map.insert(
        "host.databases.root_password",
        t.t("Changed the «MariaDB» root password"),
    );
    map.insert(
        "host.databases.root_password_requested",
        t.t("Requested a «MariaDB» root password change"),
    );
    map.insert(
        "host.db_profiles.activated",
        t.t("Activated a database server profile"),
    );
    map.insert(
        "host.db_profiles.deleted",
        t.t("Deleted a database server profile"),
    );
    map.insert(
        "host.db_profiles.saved",
        t.t("Saved a database server profile"),
    );
    map.insert(
        "host.process.kill_user",
        t.t("Host killed all processes of an account"),
    );
    map.insert(
        "host.process.kill_user_requested",
        t.t("Host received a request to kill all processes of an account"),
    );
    map.insert("host.process.signal", t.t("Host signalled a process"));
    map.insert(
        "host.process.signal_requested",
        t.t("Host received a process signal request"),
    );
    map.insert(
        "host.workspace.addon_service_config_applied",
        t.t("Applied add-on service drop-in configuration"),
    );
    map.insert(
        "host.workspace.database_charset_applied",
        t.t("Applied database character set and collation"),
    );
    map.insert(
        "host.workspace.php_ini_applied",
        t.t("Applied global server PHP INI overrides"),
    );
    map.insert("ip.deleted", t.t("Deleted an address"));
    map.insert("ip.migrated", t.t("Migrated server addresses"));
    map.insert("ip.pool.rebuilt", t.t("Rebuilt the IP address pool"));
    map.insert("ip.ranges.saved", t.t("Saved IPv6 ranges"));
    map.insert("ip.saved", t.t("Saved an address"));
    map.insert(
        "ip.sites_changed",
        t.t("Changed several sites' IP addresses"),
    );
    map.insert("ip.updated", t.t("Updated an address"));
    map.insert("lifecycle.cpanel_import", t.t("Imported from «cPanel»"));
    map.insert("lifecycle.transfer", t.t("Started a transfer"));
    map.insert(
        "mail.autoresponder.deleted",
        t.t("Deleted an autoresponder"),
    );
    map.insert("mail.autoresponder.updated", t.t("Saved an autoresponder"));
    map.insert(
        "mail.boxtrapper.lists_saved",
        t.t("Saved the BoxTrapper sender lists"),
    );
    map.insert(
        "mail.boxtrapper.queue_action",
        t.t("Acted on the BoxTrapper queue"),
    );
    map.insert(
        "mail.boxtrapper.updated",
        t.t("Updated BoxTrapper settings"),
    );
    map.insert(
        "mail.caldav_carddav.updated",
        t.t("Updated calendar and contacts"),
    );
    map.insert(
        "mail.default_address.updated",
        t.t("Updated a default address"),
    );
    map.insert(
        "mail.delivery_report.logged",
        t.t("Logged a delivery report"),
    );
    map.insert(
        "mail.domain_forwarder.created",
        t.t("Created a domain forwarder"),
    );
    map.insert(
        "mail.domain_forwarder.deleted",
        t.t("Deleted a domain forwarder"),
    );
    map.insert("mail.filter.created", t.t("Created a mail filter"));
    map.insert("mail.filter.deleted", t.t("Deleted a mail filter"));
    map.insert("mail.forwarder.created", t.t("Created a forwarder"));
    map.insert("mail.forwarder.deleted", t.t("Deleted a forwarder"));
    map.insert("mail.greylisting.saved", t.t("Saved greylisting domains"));
    map.insert("mail.import_csv", t.t("Imported mail from a «CSV»"));
    map.insert("mail.ips.updated", t.t("Updated mail addresses"));
    map.insert("mail.mailing_list.created", t.t("Created a mailing list"));
    map.insert("mail.mailing_list.deleted", t.t("Deleted a mailing list"));
    map.insert(
        "mail.mailing_list.moderated",
        t.t("Decided held mailing list messages"),
    );
    map.insert(
        "mail.mailing_list.password_changed",
        t.t("Changed a mailing list administrator password"),
    );
    map.insert(
        "mail.mailing_list.password_reset",
        t.t("Reset a mailing list administrator password"),
    );
    map.insert(
        "mail.mailing_list.policy_saved",
        t.t("Saved a mailing list posting policy"),
    );
    map.insert(
        "mail.mailing_lists.restarted",
        t.t("Restarted mailing list delivery"),
    );
    map.insert(
        "mail.maintenance.repair_submitted",
        t.t("Queued a mailbox permission repair"),
    );
    map.insert(
        "mail.marketing.campaigns_pause",
        t.t("Paused a mail campaign"),
    );
    map.insert(
        "mail.marketing.campaigns_remove",
        t.t("Removed a mail campaign"),
    );
    map.insert(
        "mail.marketing.campaigns_save",
        t.t("Saved a mail campaign"),
    );
    map.insert(
        "mail.marketing.campaigns_start",
        t.t("Started a mail campaign"),
    );
    map.insert(
        "mail.marketing.campaigns_test",
        t.t("Sent a test campaign message"),
    );
    map.insert(
        "mail.marketing.flows_duplicate",
        t.t("Duplicated a mail flow"),
    );
    map.insert("mail.marketing.flows_remove", t.t("Removed a mail flow"));
    map.insert("mail.marketing.flows_save", t.t("Saved a mail flow"));
    map.insert(
        "mail.marketing.flows_toggle",
        t.t("Turned a mail flow on or off"),
    );
    map.insert("mail.marketing.groups_add", t.t("Added a subscriber group"));
    map.insert(
        "mail.marketing.groups_remove",
        t.t("Removed a subscriber group"),
    );
    map.insert(
        "mail.marketing.subscribers_import",
        t.t("Imported subscribers"),
    );
    map.insert("mail.marketing.subscribers_move", t.t("Moved a subscriber"));
    map.insert(
        "mail.marketing.subscribers_remove",
        t.t("Removed a subscriber"),
    );
    map.insert(
        "mail.marketing.subscribers_status",
        t.t("Changed a subscriber status"),
    );
    map.insert(
        "mail.marketing.suppressed_add",
        t.t("Added a suppressed address"),
    );
    map.insert(
        "mail.marketing.suppressed_remove",
        t.t("Removed a suppressed address"),
    );
    map.insert(
        "mail.marketing.suppressed_scan",
        t.t("Scanned subscribers for invalid domains"),
    );
    map.insert(
        "mail.marketing.templates_duplicate",
        t.t("Duplicated a mail template"),
    );
    map.insert(
        "mail.marketing.templates_remove",
        t.t("Removed a mail template"),
    );
    map.insert(
        "mail.marketing.templates_save",
        t.t("Saved a mail template"),
    );
    map.insert("mail.outbound.deleted", t.t("Deleted held outgoing mail"));
    map.insert("mail.outbound.held", t.t("Held outgoing mail"));
    map.insert("mail.outbound.released", t.t("Released held outgoing mail"));
    map.insert(
        "mail.quarantine.agent.change_requested",
        t.t("Requested a quarantine change"),
    );
    map.insert("mail.queue.held_delete", t.t("Deleted held messages"));
    map.insert("mail.queue.held_release", t.t("Released held messages"));
    map.insert(
        "mail.routing.rolled_back",
        t.t("Restored mail routing after a failed apply"),
    );
    map.insert("mail.routing.saved", t.t("Saved email routing"));
    map.insert("mail.spam_settings.updated", t.t("Updated spam settings"));
    map.insert("mailbox.deleted", t.t("Deleted a mailbox"));
    map.insert(
        "monitoring.process_killer.run",
        t.t("Ran the background process killer on the host"),
    );
    map.insert("panel.backups.created", t.t("Created a panel snapshot"));
    map.insert("panel.backups.deleted", t.t("Deleted a panel snapshot"));
    map.insert("panel.backups.restored", t.t("Restored a panel snapshot"));
    map.insert("panel.backups.uploaded", t.t("Uploaded a panel snapshot"));
    map.insert("panel.branding.favicon_removed", t.t("Removed the favicon"));
    map.insert(
        "panel.branding.favicon_uploaded",
        t.t("Uploaded the favicon"),
    );
    map.insert("panel.branding.logo_removed", t.t("Removed the panel logo"));
    map.insert(
        "panel.branding.logo_uploaded",
        t.t("Uploaded the panel logo"),
    );
    map.insert("panel.branding.updated", t.t("Updated branding"));
    map.insert(
        "panel.languages.catalog_removed",
        t.t("Removed an uploaded translation catalog"),
    );
    map.insert(
        "panel.languages.catalog_uploaded",
        t.t("Uploaded a translation catalog"),
    );
    map.insert("panel.languages.copied", t.t("Copied a locale"));
    map.insert("panel.languages.copy_removed", t.t("Deleted a locale copy"));
    map.insert(
        "panel.languages.updated",
        t.t("Updated the offered languages"),
    );
    map.insert("panel.settings.updated", t.t("Updated panel settings"));
    map.insert("plan.created", t.t("Created a plan"));
    map.insert("plan.deleted", t.t("Deleted a plan"));
    map.insert("plan.updated", t.t("Updated a plan"));
    map.insert(
        "qualification.operation",
        t.t("Requested an operation in qualification mode"),
    );
    map.insert("rbac.denied", t.t("Denied by a role"));
    map.insert("reconcile.applied", t.t("Applied a generation"));
    map.insert(
        "reconcile.attention_resolved",
        t.t("Resolved reconciler attention"),
    );
    map.insert("reconcile.failed", t.t("Reconcile failed"));
    map.insert("reconcile.recovered", t.t("Recovered a generation"));
    map.insert("reconcile.rolled_back", t.t("Rolled back a generation"));
    map.insert(
        "reseller.acl_list.applied",
        t.t("Applied a privilege list to resellers"),
    );
    map.insert(
        "reseller.acl_list.deleted",
        t.t("Deleted a reseller privilege list"),
    );
    map.insert(
        "reseller.acl_list.saved",
        t.t("Saved a reseller privilege list"),
    );
    map.insert("reseller.created", t.t("Created a reseller"));
    map.insert("reseller.deleted", t.t("Deleted a reseller"));
    map.insert("reseller.email.sent", t.t("Emailed all resellers"));
    map.insert("reseller.suspended", t.t("Suspended a reseller"));
    map.insert("reseller.unsuspended", t.t("Unsuspended a reseller"));
    map.insert("reseller.updated", t.t("Updated a reseller"));
    map.insert("restore.completed", t.t("Finished a restore"));
    map.insert("security.lockout.cleared", t.t("Lifted a sign-in lock"));
    map.insert(
        "security.sign_in_policy.updated",
        t.t("Saved the sign-in policy"),
    );
    map.insert(
        "security.ssh.key.change_requested",
        t.t("Requested an SSH key change"),
    );
    map.insert(
        "security.ssh.service",
        t.t("Started or stopped the SSH service"),
    );
    map.insert(
        "server.addon_service.config_updated",
        t.t("Updated add-on service drop-in configuration"),
    );
    map.insert("server.alerts.updated", t.t("Updated alert rules"));
    map.insert(
        "server.announcement.archived",
        t.t("Archived an announcement"),
    );
    map.insert(
        "server.announcement.created",
        t.t("Published an announcement"),
    );
    map.insert(
        "server.announcement.updated",
        t.t("Updated an announcement"),
    );
    map.insert(
        "server.app_installer.install_requested",
        t.t("Requested application installation onto a domain"),
    );
    map.insert(
        "server.app_installer.job_submitted",
        t.t("Submitted an application installer host job"),
    );
    map.insert(
        "server.app_installer.remove_requested",
        t.t("Requested removal of an installed application"),
    );
    map.insert("server.backup_run.failed", t.t("Backup run failed"));
    map.insert(
        "server.benchmark.run",
        t.t("Requested a bounded server benchmark"),
    );
    map.insert(
        "server.config_as_code.applied",
        t.t("Imported configuration files"),
    );
    map.insert(
        "server.config_as_code.exported",
        t.t("Exported the configuration"),
    );
    map.insert(
        "server.container.app.install",
        t.t("Installed a container app"),
    );
    map.insert(
        "server.container.catalog_imported",
        t.t("Updated the container app catalog"),
    );
    map.insert(
        "server.container.container.commit",
        t.t("Saved a container as an image"),
    );
    map.insert(
        "server.container.engine.repair",
        t.t("Repaired container storage"),
    );
    map.insert(
        "server.container.image.build",
        t.t("Built a container image"),
    );
    map.insert(
        "server.container.image.export",
        t.t("Exported a container image"),
    );
    map.insert(
        "server.container.image.import",
        t.t("Imported container images"),
    );
    map.insert(
        "server.container.image.prune",
        t.t("Removed unused container images"),
    );
    map.insert(
        "server.container.image.pull",
        t.t("Pulled a container image"),
    );
    map.insert(
        "server.container.image.push",
        t.t("Pushed a container image"),
    );
    map.insert(
        "server.container.image.remove",
        t.t("Removed a container image"),
    );
    map.insert(
        "server.container.network.create",
        t.t("Created a container network"),
    );
    map.insert(
        "server.container.network.prune",
        t.t("Removed unused container networks"),
    );
    map.insert(
        "server.container.network.remove",
        t.t("Removed a container network"),
    );
    map.insert(
        "server.container.policy_saved",
        t.t("Changed the container trust policy"),
    );
    map.insert(
        "server.container.registry.login",
        t.t("Logged in to a container registry"),
    );
    map.insert(
        "server.container.registry.logout",
        t.t("Logged out of a container registry"),
    );
    map.insert(
        "server.container.stack.network",
        t.t("Changed the networks of a compose stack"),
    );
    map.insert(
        "server.container.stack.remove",
        t.t("Removed a compose stack"),
    );
    map.insert(
        "server.container.stack.restart",
        t.t("Restarted a compose stack"),
    );
    map.insert(
        "server.container.stack.restart-policy",
        t.t("Changed a container restart policy"),
    );
    map.insert("server.container.stack.save", t.t("Saved a compose stack"));
    map.insert(
        "server.container.stack.start",
        t.t("Started a compose stack"),
    );
    map.insert(
        "server.container.stack.stop",
        t.t("Stopped a compose stack"),
    );
    map.insert(
        "server.container.stack.update",
        t.t("Updated the images of a compose stack"),
    );
    map.insert(
        "server.container.terminal_closed",
        t.t("Closed a container terminal"),
    );
    map.insert(
        "server.container.terminal_opened",
        t.t("Opened a container terminal"),
    );
    map.insert(
        "server.container.volume.create",
        t.t("Created a container volume"),
    );
    map.insert(
        "server.container.volume.prune",
        t.t("Removed unused container volumes"),
    );
    map.insert(
        "server.container.volume.remove",
        t.t("Removed a container volume"),
    );
    map.insert(
        "server.daemon_profile.updated",
        t.t("Changed the supervisor profile"),
    );
    map.insert(
        "server.daemon.action",
        t.t("Started, stopped or restarted a daemon"),
    );
    map.insert("server.daemon.created", t.t("Added a supervised daemon"));
    map.insert("server.daemon.removed", t.t("Removed a supervised daemon"));
    map.insert("server.daemon.updated", t.t("Changed a supervised daemon"));
    map.insert(
        "server.databases.access_hosts_pushed",
        t.t("Pushed the additional database access hosts"),
    );
    map.insert(
        "server.databases.access_hosts_updated",
        t.t("Saved the additional database access hosts"),
    );
    map.insert(
        "server.databases.mapped",
        t.t("Assigned databases to an account"),
    );
    map.insert(
        "server.databases.mongodb_auth",
        t.t("Changed «MongoDB» access control"),
    );
    map.insert(
        "server.databases.mongodb_created",
        t.t("Created a «MongoDB» database"),
    );
    map.insert(
        "server.databases.mongodb_deleted",
        t.t("Deleted «MongoDB» databases"),
    );
    map.insert(
        "server.databases.mongodb_imported",
        t.t("Uploaded a «MongoDB» archive"),
    );
    map.insert(
        "server.databases.phpmyadmin_access",
        t.t("Changed «phpMyAdmin» access"),
    );
    map.insert(
        "server.databases.postgresql_client_auth",
        t.t("Edited the «PostgreSQL» client authentication rules"),
    );
    map.insert(
        "server.databases.postgresql_data_directory",
        t.t("Moved the «PostgreSQL» data directory"),
    );
    map.insert(
        "server.databases.postgresql_roles_created",
        t.t("Created «PostgreSQL» account roles"),
    );
    map.insert(
        "server.databases.quota_updated",
        t.t("Changed a database size limit"),
    );
    map.insert(
        "server.databases.redis_flushed",
        t.t("Cleared a «Redis» database"),
    );
    map.insert(
        "server.databases.redis_key_deleted",
        t.t("Deleted a «Redis» key"),
    );
    map.insert(
        "server.databases.redis_key_saved",
        t.t("Saved a «Redis» key"),
    );
    map.insert(
        "server.databases.service_backup",
        t.t("Backed up a database service"),
    );
    map.insert(
        "server.databases.service_backup_deleted",
        t.t("Deleted a database service backup"),
    );
    map.insert(
        "server.databases.service_config",
        t.t("Edited a database service configuration file"),
    );
    map.insert(
        "server.databases.service_control",
        t.t("Changed the state of a database service"),
    );
    map.insert(
        "server.databases.service_password",
        t.t("Changed a database service password"),
    );
    map.insert(
        "server.databases.service_restore",
        t.t("Restored a database service backup"),
    );
    map.insert(
        "server.databases.service_settings",
        t.t("Changed the settings of a database service"),
    );
    map.insert(
        "server.databases.service_version",
        t.t("Switched the version of a database service"),
    );
    map.insert(
        "server.databases.settings_updated",
        t.t("Changed the «MariaDB» server settings"),
    );
    map.insert(
        "server.databases.tuning_applied",
        t.t("Applied «MariaDB» tuning drop-in configuration"),
    );
    map.insert(
        "server.databases.tuning_rolled_back",
        t.t("Rolled back «MariaDB» tuning drop-in configuration"),
    );
    map.insert(
        "server.ddns_record.created",
        t.t("Added a dynamic DNS record"),
    );
    map.insert(
        "server.ddns_record.removed",
        t.t("Removed a dynamic DNS record"),
    );
    map.insert(
        "server.ddns_record.updated",
        t.t("Changed a dynamic DNS record"),
    );
    map.insert("server.ddns.updated", t.t("Changed the dynamic DNS check"));
    map.insert(
        "server.default_index.reset",
        t.t("Reset site index filename ordering"),
    );
    map.insert(
        "server.default_index.updated",
        t.t("Updated site index filename ordering"),
    );
    map.insert(
        "server.demo_mode.updated",
        t.t("Changed the demo mode accounts"),
    );
    map.insert(
        "server.distro_packages.change_requested",
        t.t("Requested a reviewed distribution package change"),
    );
    map.insert(
        "server.distro_packages.job_submitted",
        t.t("Submitted a distribution package host job"),
    );
    map.insert("server.dns_cleanup.done", t.t("Ran the DNS cleanup"));
    map.insert(
        "server.dns-cluster.inbound_issued",
        t.t("Issued a DNS cluster token"),
    );
    map.insert(
        "server.dns-cluster.inbound_revoked",
        t.t("Revoked a DNS cluster token"),
    );
    map.insert(
        "server.dns-cluster.member_added",
        t.t("Added a DNS cluster member"),
    );
    map.insert(
        "server.dns-cluster.member_removed",
        t.t("Removed a DNS cluster member"),
    );
    map.insert(
        "server.dns-cluster.member_reset",
        t.t("Re-enabled a DNS cluster member"),
    );
    map.insert(
        "server.dns-cluster.member_updated",
        t.t("Changed a DNS cluster member"),
    );
    map.insert(
        "server.dns-cluster.settings_saved",
        t.t("Saved the DNS cluster settings"),
    );
    map.insert(
        "server.dns-cluster.synced",
        t.t("Synchronized DNS zones across the cluster"),
    );
    map.insert(
        "server.domain_forward.certificate",
        t.t("Issued the certificate of a domain forward"),
    );
    map.insert(
        "server.domain_forward.created",
        t.t("Added a domain forward"),
    );
    map.insert(
        "server.domain_forward.removed",
        t.t("Removed a domain forward"),
    );
    map.insert(
        "server.error_reporting.saved",
        t.t("Changed error reporting"),
    );
    map.insert(
        "server.error_reporting.tested",
        t.t("Sent an error reporting test event"),
    );
    map.insert("server.fine_settings.updated", t.t("Updated fine settings"));
    map.insert("server.frp_client.updated", t.t("Changed the frp client"));
    map.insert("server.frp_server.updated", t.t("Changed the frp server"));
    map.insert("server.frp_tunnel.created", t.t("Added an frp tunnel"));
    map.insert("server.frp_tunnel.removed", t.t("Removed an frp tunnel"));
    map.insert("server.frp_tunnel.updated", t.t("Changed an frp tunnel"));
    map.insert("server.frp.installed", t.t("Installed frp"));
    map.insert(
        "server.ftp-log.raw_downloaded",
        t.t("Downloaded a raw FTP log"),
    );
    map.insert(
        "server.ftp.settings_updated",
        t.t("Changed the FTP server settings"),
    );
    map.insert("server.hook.called", t.t("A webhook was called"));
    map.insert("server.hook.created", t.t("Added a webhook"));
    map.insert("server.hook.deleted", t.t("Deleted a hook"));
    map.insert("server.hook.ran", t.t("Ran a lifecycle hook"));
    map.insert("server.hook.registered", t.t("Registered a hook"));
    map.insert("server.hook.removed", t.t("Removed a webhook"));
    map.insert("server.hook.reordered", t.t("Changed the hook order"));
    map.insert("server.hook.rotated", t.t("Issued a new webhook key"));
    map.insert("server.hook.updated", t.t("Enabled or disabled a hook"));
    map.insert("server.hostname_change", t.t("Changed the hostname"));
    map.insert(
        "server.hostname_record.added",
        t.t("Added an A record for the hostname"),
    );
    map.insert(
        "server.hosts_entry.created",
        t.t("Added a hosts file entry"),
    );
    map.insert(
        "server.hosts_entry.removed",
        t.t("Removed a hosts file entry"),
    );
    map.insert(
        "server.hosts_entry.updated",
        t.t("Changed a hosts file entry"),
    );
    map.insert(
        "server.inplace.cleanup_requested",
        t.t("Started the removal of the old panel after an in-place migration"),
    );
    map.insert(
        "server.inplace.rollback_requested",
        t.t("Started the rollback of an in-place migration"),
    );
    map.insert(
        "server.inplace.verify_requested",
        t.t("Started the checks of an in-place migration again"),
    );
    map.insert("server.log_cleanup.ran", t.t("Cleaned up server logs"));
    map.insert(
        "server.logs.raw.downloaded",
        t.t("Downloaded a raw web server log"),
    );
    map.insert(
        "server.mail_auth.queued",
        t.t("Started the DKIM and SPF job"),
    );
    map.insert(
        "server.mail_maintenance.repair_requested",
        t.t("Requested a mailbox permission repair"),
    );
    map.insert(
        "server.mail_policy.advanced_saved",
        t.t("Saved advanced Postfix options"),
    );
    map.insert(
        "server.mail_policy.backup_created",
        t.t("Created a mail configuration backup"),
    );
    map.insert(
        "server.mail_policy.country_saved",
        t.t("Saved the incoming mail country filter"),
    );
    map.insert(
        "server.mail_policy.greylist_saved",
        t.t("Saved greylisting domains"),
    );
    map.insert(
        "server.mail_policy.reset",
        t.t("Reset the mail configuration"),
    );
    map.insert(
        "server.mail_policy.restored",
        t.t("Restored a mail configuration backup"),
    );
    map.insert(
        "server.mail_policy.spamd_saved",
        t.t("Saved the spam filter startup options"),
    );
    map.insert(
        "server.mail_reports.limits_saved",
        t.t("Saved mail reporting limits"),
    );
    map.insert(
        "server.maintenance_schedule.saved",
        t.t("Saved the panel job schedule"),
    );
    map.insert(
        "server.metrics_export.saved",
        t.t("Changed the metrics endpoint"),
    );
    map.insert(
        "server.nginx_proxy.cache_disabled",
        t.t("Turned the response cache off for accounts"),
    );
    map.insert(
        "server.nginx_proxy.cache_enabled",
        t.t("Turned the response cache on for accounts"),
    );
    map.insert(
        "server.nginx_proxy.cache_purged",
        t.t("Purged the response cache of accounts"),
    );
    map.insert(
        "server.nginx_proxy.rule_added",
        t.t("Added a reverse proxy rule"),
    );
    map.insert(
        "server.nginx_proxy.rule_removed",
        t.t("Removed a reverse proxy rule"),
    );
    map.insert("server.nodes.invited", t.t("Created a server link code"));
    map.insert("server.nodes.joined", t.t("Accepted a server link"));
    map.insert("server.nodes.link_failed", t.t("Failed to link a server"));
    map.insert("server.nodes.linked", t.t("Linked a server"));
    map.insert(
        "server.nodes.pin_announced",
        t.t("Told linked servers about a renewed certificate"),
    );
    map.insert(
        "server.nodes.repinned",
        t.t("Pinned a new certificate of a linked server"),
    );
    map.insert("server.nodes.unlinked", t.t("Unlinked a server"));
    map.insert("server.nodes.updated", t.t("Changed a linked server"));
    map.insert("server.nodes.verified", t.t("Verified a linked server"));
    map.insert(
        "server.notification-templates.reset",
        t.t("Reset a notification template"),
    );
    map.insert(
        "server.notification-templates.saved",
        t.t("Saved a notification template"),
    );
    map.insert(
        "server.notification-templates.tested",
        t.t("Sent a test notification"),
    );
    map.insert(
        "server.notifications.tested",
        t.t("Sent a test notification"),
    );
    map.insert(
        "server.notifications.updated",
        t.t("Updated notification settings"),
    );
    map.insert(
        "server.notifications.webhook_key_created",
        t.t("Created a webhook signing key"),
    );
    map.insert(
        "server.one_click.deploy_requested",
        t.t("Requested one-click application deployment"),
    );
    map.insert(
        "server.one_click.job_submitted",
        t.t("Submitted a one-click deployment host job"),
    );
    map.insert(
        "server.openlitespeed.config_applied",
        t.t("Applied «OpenLiteSpeed» configuration"),
    );
    map.insert(
        "server.openlitespeed.config_rolled_back",
        t.t("Rolled back «OpenLiteSpeed» configuration"),
    );
    map.insert(
        "server.openlitespeed.service_action",
        t.t("Controlled the «OpenLiteSpeed» service"),
    );
    map.insert(
        "server.panel_access.binding_applied",
        t.t("Moved the panel address"),
    );
    map.insert(
        "server.panel_access.binding_confirmed",
        t.t("Kept the new panel address"),
    );
    map.insert(
        "server.panel_access.binding_reverted",
        t.t("Went back to the previous panel address"),
    );
    map.insert(
        "server.panel_access.gate_saved",
        t.t("Saved the panel access rules"),
    );
    map.insert(
        "server.panel_access.reset",
        t.t("Reset panel access from the server shell"),
    );
    map.insert(
        "server.panel_access.service_requested",
        t.t("Reloaded or restarted the panel service"),
    );
    map.insert("server.panel_tls.saved", t.t("Saved the panel TLS policy"));
    map.insert(
        "server.php_guardian.updated",
        t.t("Changed the PHP-FPM guardian"),
    );
    map.insert(
        "server.php.domain.changed",
        t.t("Changed the PHP settings of a domain"),
    );
    map.insert(
        "server.php.ini.updated",
        t.t("Updated server PHP INI overrides"),
    );
    map.insert("server.plugin.deleted", t.t("Deleted a plugin"));
    map.insert("server.plugin.installed", t.t("Installed a plugin package"));
    map.insert(
        "server.process.kill_user",
        t.t("Killed all processes of an account"),
    );
    map.insert(
        "server.process.kill_user_requested",
        t.t("Requested killing all processes of an account"),
    );
    map.insert("server.process.signal", t.t("Signalled a process"));
    map.insert(
        "server.process.signal_requested",
        t.t("Requested a process signal"),
    );
    map.insert("server.quota_init", t.t("Initialized quotas"));
    map.insert("server.ram_disk.created", t.t("Mounted a RAM disk"));
    map.insert("server.ram_disk.removed", t.t("Removed a RAM disk"));
    map.insert(
        "server.remote_service_ips.saved",
        t.t("Saved remote service IPs"),
    );
    map.insert("server.resolvers.saved", t.t("Saved the server resolvers"));
    map.insert("server.roles.saved", t.t("Changed the server roles"));
    map.insert(
        "server.root_password.change_requested",
        t.t("Requested a root password change"),
    );
    map.insert(
        "server.root_password.changed",
        t.t("Changed the root password"),
    );
    map.insert("server.saved_command.created", t.t("Added a saved command"));
    map.insert(
        "server.saved_command.removed",
        t.t("Removed a saved command"),
    );
    map.insert(
        "server.saved_command.updated",
        t.t("Changed a saved command"),
    );
    map.insert("server.script.created", t.t("Added a library script"));
    map.insert("server.script.removed", t.t("Removed a library script"));
    map.insert("server.script.updated", t.t("Changed a library script"));
    map.insert(
        "server.search_index.rebuilt",
        t.t("Rebuilt the panel search index"),
    );
    map.insert(
        "server.sec.admin_group.change_requested",
        t.t("Requested an administrator group change"),
    );
    map.insert(
        "server.sec.admin_group.changed",
        t.t("Changed the administrator group"),
    );
    map.insert(
        "server.sec.antivirus-scope.saved",
        t.t("Saved the antivirus scanner configuration"),
    );
    map.insert(
        "server.sec.auto-dns.saved",
        t.t("Saved automatic DNS records"),
    );
    map.insert("server.sec.autossl.run", t.t("Requested an AutoSSL run"));
    map.insert("server.sec.autossl.saved", t.t("Saved AutoSSL settings"));
    map.insert(
        "server.sec.dns-providers.record_created",
        t.t("Created a provider DNS record"),
    );
    map.insert(
        "server.sec.dns-providers.record_removed",
        t.t("Removed a provider DNS record"),
    );
    map.insert(
        "server.sec.dns-providers.record_updated",
        t.t("Updated a provider DNS record"),
    );
    map.insert(
        "server.sec.external_auth.saved",
        t.t("Saved the identity providers"),
    );
    map.insert(
        "server.sec.external_auth.unlinked",
        t.t("Removed a linked external identity"),
    );
    map.insert(
        "server.sec.fork-bomb.saved",
        t.t("Saved shell fork bomb protection"),
    );
    map.insert(
        "server.sec.outbound-spam.saved",
        t.t("Saved outbound sending limits"),
    );
    map.insert(
        "server.sec.php_functions.updated",
        t.t("Updated disabled PHP functions"),
    );
    map.insert(
        "server.sec.process-killer.saved",
        t.t("Saved the background process killer"),
    );
    map.insert(
        "server.sec.security_questions.reset",
        t.t("Reset the security questions of a user"),
    );
    map.insert(
        "server.sec.security_questions.saved",
        t.t("Saved the verified-address policy"),
    );
    map.insert(
        "server.sec.smtp-restrictions.saved",
        t.t("Saved outbound SMTP restrictions"),
    );
    map.insert(
        "server.sec.ssh_autoban.unban",
        t.t("Unbanned an SSH address"),
    );
    map.insert(
        "server.sec.ssh_autoban.updated",
        t.t("Updated the SSH auto-ban rule"),
    );
    map.insert(
        "server.sec.traceroute.saved",
        t.t("Saved traceroute access"),
    );
    map.insert(
        "server.sec.waf-rules.deployed",
        t.t("Deployed custom firewall rules"),
    );
    map.insert(
        "server.sec.waf-rules.discarded",
        t.t("Discarded staged firewall rules"),
    );
    map.insert(
        "server.sec.waf-rules.saved",
        t.t("Saved custom firewall rules"),
    );
    map.insert(
        "server.sec.waf-vendors.installed",
        t.t("Installed a firewall rule vendor"),
    );
    map.insert(
        "server.sec.waf-vendors.removed",
        t.t("Removed a firewall rule vendor"),
    );
    map.insert(
        "server.sec.waf-vendors.saved",
        t.t("Saved firewall rule vendors"),
    );
    map.insert(
        "server.sec.webdisk-tls.saved",
        t.t("Saved Web Disk TLS settings"),
    );
    map.insert(
        "server.security_tools.antivirus_deleted",
        t.t("Deleted an infected file from an account"),
    );
    map.insert(
        "server.security_tools.antivirus_quarantined",
        t.t("Quarantined a flagged file from an account"),
    );
    map.insert("server.services.pear", t.t("Changed a PEAR package"));
    map.insert("server.services.pear_change", t.t("Changed a PEAR package"));
    map.insert(
        "server.services.process_killer",
        t.t("Ran the background process killer"),
    );
    map.insert(
        "server.services.process_killer_run",
        t.t("Ran the background process killer"),
    );
    map.insert("server.services.read", t.t("Read a services observation"));
    map.insert("server.settings.updated", t.t("Updated server settings"));
    map.insert(
        "server.settings.web_refused",
        t.t("Kept the previous web server directives after a failed test"),
    );
    map.insert(
        "server.site_software.artifact_stored",
        t.t("Stored a signed application release"),
    );
    map.insert(
        "server.site_software.catalog_imported",
        t.t("Imported a signed application catalog"),
    );
    map.insert(
        "server.site_software.instance_job_submitted",
        t.t("Submitted a job for an installed application"),
    );
    map.insert(
        "server.site_software.updated",
        t.t("Changed the offered site software"),
    );
    map.insert("server.skeleton.removed", t.t("Removed a skeleton file"));
    map.insert("server.skeleton.saved", t.t("Saved a skeleton file"));
    map.insert(
        "server.source_build.rebuild",
        t.t("Rebuilt a source-built module after a package update"),
    );
    map.insert(
        "server.ssh.jail.updated",
        t.t("Changed the login shell isolation"),
    );
    map.insert("server.ssh.login_alarm", t.t("Changed the SSH login alarm"));
    map.insert(
        "server.ssh.settings.refused",
        t.t("SSH sign-in settings were refused"),
    );
    map.insert(
        "server.ssh.settings.updated",
        t.t("Changed the SSH sign-in settings"),
    );
    map.insert(
        "server.support.bundle_downloaded",
        t.t("Downloaded a support bundle"),
    );
    map.insert("server.swap.changed", t.t("Changed the swap file"));
    map.insert(
        "server.system_mail.saved",
        t.t("Saved system mailbox forwarding"),
    );
    map.insert(
        "server.system_user.password_changed",
        t.t("Changed a system user password"),
    );
    map.insert("server.task.created", t.t("Added a server task"));
    map.insert("server.task.log_cleared", t.t("Cleared a server task log"));
    map.insert("server.task.removed", t.t("Removed a server task"));
    map.insert("server.task.run_requested", t.t("Ran a server task"));
    map.insert("server.task.updated", t.t("Changed a server task"));
    map.insert("server.theme.cloned", t.t("Cloned a theme"));
    map.insert("server.theme.deleted", t.t("Deleted a theme package"));
    map.insert("server.theme.installed", t.t("Installed a theme package"));
    map.insert(
        "server.timezone.changed",
        t.t("Changed the server time zone"),
    );
    map.insert("server.trigger.created", t.t("Added an event trigger"));
    map.insert("server.trigger.removed", t.t("Removed an event trigger"));
    map.insert("server.trigger.updated", t.t("Changed an event trigger"));
    map.insert(
        "server.trusted_proxies.applied",
        t.t("Activated the trusted proxy policy"),
    );
    map.insert(
        "server.trusted_proxies.saved",
        t.t("Saved the trusted proxy policy"),
    );
    map.insert(
        "server.update_preferences.saved",
        t.t("Saved the update preferences"),
    );
    map.insert(
        "server.upgrade.packages",
        t.t("Requested the packages of the installed release"),
    );
    map.insert("server.upgrade.preflight", t.t("Ran upgrade preflight"));
    map.insert("server.upgrade.read", t.t("Read upgrade status"));
    map.insert("server.upgrade.start", t.t("Requested an upgrade"));
    map.insert("server.users_email.sent", t.t("Emailed all users"));
    map.insert(
        "server.watchdog.updated",
        t.t("Changed the service watchdog"),
    );
    map.insert(
        "server.web_stack.applied",
        t.t("Applied server web stack profile and limits"),
    );
    map.insert(
        "server.web_stats.process_requested",
        t.t("Started a web statistics run for an account"),
    );
    map.insert(
        "server.web_stats.reseller_locks_saved",
        t.t("Updated the statistics engine locks of a reseller"),
    );
    map.insert(
        "server.web_stats.saved",
        t.t("Updated the web statistics configuration"),
    );
    map.insert(
        "server.web_template.reverted",
        t.t("Restored a shipped web template"),
    );
    map.insert("server.web_template.saved", t.t("Saved a web template"));
    map.insert("service_user.created", t.t("Created service user"));
    map.insert("service_user.deleted", t.t("Deleted service user"));
    map.insert("service_user.updated", t.t("Updated service user"));
    map.insert(
        "services.manager.requested",
        t.t("Requested a service management job"),
    );
    map.insert("setup.wizard.completed", t.t("Finished the setup wizard"));
    map.insert(
        "software.container.catalog",
        t.t("Updated the container app catalog"),
    );
    map.insert(
        "software.container.op",
        t.t("Changed a rootless container store"),
    );
    map.insert(
        "software.container.policy",
        t.t("Changed the container trust policy"),
    );
    map.insert(
        "ssl_store.created",
        t.t("Created SSL keys, requests or certificates"),
    );
    map.insert(
        "ssl_store.imported",
        t.t("Imported an SSL key or certificate"),
    );
    map.insert("ssl_store.removed", t.t("Deleted a stored SSL item"));
    map.insert("ssl_store.renamed", t.t("Renamed a stored SSL item"));
    map.insert(
        "ssl_store.service_installed",
        t.t("Installed a stored certificate for the mail services"),
    );
    map.insert(
        "temporary_login.created",
        t.t("Created a temporary sign-in link"),
    );
    map.insert("temporary_login.opened", t.t("Opened a temporary session"));
    map.insert(
        "temporary_login.refused",
        t.t("Refused a temporary session request"),
    );
    map.insert("temporary_login.request", t.t("Temporary session request"));
    map.insert(
        "temporary_login.revoked",
        t.t("Revoked a temporary sign-in link"),
    );
    map.insert(
        "transfer.account.cutover",
        t.t("Finished the cutover of a live transfer"),
    );
    map.insert(
        "transfer.account.frozen",
        t.t("Froze the source of a live transfer"),
    );
    map.insert(
        "transfer.account.live_reverted",
        t.t("Reverted the cutover of an account"),
    );
    map.insert(
        "transfer.account.synced",
        t.t("Finished the final sync of a live transfer"),
    );
    map.insert("transfer.completed", t.t("Finished a transfer"));
    map.insert(
        "transfer.execution.reverted",
        t.t("Reverted a live transfer"),
    );
    map.insert(
        "transfer.live.cutover",
        t.t("Cut an account over to its destination"),
    );
    map.insert(
        "transfer.live.frozen",
        t.t("Suspended an account for its final sync"),
    );
    map.insert(
        "transfer.live.reverted",
        t.t("Took back a live transfer on the source"),
    );
    map.insert(
        "transfer.session.deleted",
        t.t("Removed a cancelled transfer session"),
    );
    map.insert("upgrade.failed", t.t("Upgrade failed"));
    map.insert(
        "upgrade.handoff_accepted",
        t.t("Handed an upgrade to the coordinator"),
    );
    map.insert(
        "upgrade.handoff_failed",
        t.t("Upgrade handoff was not confirmed"),
    );
    map.insert(
        "upgrade.handoff_requested",
        t.t("Requested an upgrade handoff"),
    );
    map.insert(
        "upgrade.packages_queued",
        t.t("Queued the packages of the installed release"),
    );
    map.insert("upgrade.recovered", t.t("Recovered an upgrade"));
    map.insert(
        "upgrade.recovery_observed",
        t.t("Observed an upgrade recovery state"),
    );
    map.insert("upgrade.refused", t.t("Refused an upgrade"));
    map.insert(
        "upgrade.retirement_pending",
        t.t("Upgrade awaits lifecycle retirement"),
    );
    map.insert("upgrade.rollback_failed", t.t("Upgrade rollback failed"));
    map.insert("upgrade.rolled_back", t.t("Rolled back an upgrade"));
    map.insert("upgrade.start_accepted", t.t("Upgrade start was accepted"));
    map.insert("upgrade.start_requested", t.t("Requested an upgrade start"));
    map.insert("upgrade.started", t.t("Started an upgrade"));
    map.insert("upgrade.succeeded", t.t("Finished an upgrade"));
    map.insert(
        "web_features.directory_privacy.updated",
        t.t("Updated directory privacy"),
    );
    map.insert(
        "webmail.attachment.downloaded",
        t.t("Downloaded an attachment"),
    );
    map.insert(
        "webmail.boxtrapper.lists_saved",
        t.t("Saved the BoxTrapper sender lists from webmail"),
    );
    map.insert(
        "webmail.boxtrapper.queue_action",
        t.t("Acted on the BoxTrapper queue from webmail"),
    );
    map.insert(
        "webmail.boxtrapper.updated",
        t.t("Updated BoxTrapper settings from webmail"),
    );
    map.insert(
        "webmail.calendar.share_revoked",
        t.t("Revoked a calendar share"),
    );
    map.insert("webmail.calendar.shared", t.t("Shared a calendar"));
    map.insert(
        "webmail.contact.metadata_written",
        t.t("Saved contact details"),
    );
    map.insert("webmail.draft.saved", t.t("Saved a draft"));
    map.insert("webmail.identity.created", t.t("Created a mail identity"));
    map.insert(
        "webmail.mailbox-settings.updated",
        t.t("Changed mailbox contact and delivery settings"),
    );
    map.insert(
        "webmail.mailing_list.member_added",
        t.t("Added a mailing list member as list administrator"),
    );
    map.insert(
        "webmail.mailing_list.member_removed",
        t.t("Removed a mailing list member as list administrator"),
    );
    map.insert(
        "webmail.mailing_list.moderated",
        t.t("Decided held mailing list messages as moderator"),
    );
    map.insert(
        "webmail.mailing_list.subscribed",
        t.t("Subscribed the mailbox to a mailing list"),
    );
    map.insert(
        "webmail.mailing_list.unsubscribed",
        t.t("Unsubscribed the mailbox from a mailing list"),
    );
    map.insert("webmail.message.sent", t.t("Sent a message"));
    map.insert(
        "webmail.password_changed",
        t.t("Changed own mailbox password"),
    );
    map.insert(
        "webmail.search_index.rebuild_requested",
        t.t("Requested a search index rebuild"),
    );
    map.insert(
        "webmail.spam_preferences.updated",
        t.t("Saved own mailbox spam preferences"),
    );
    map.insert(
        "webmail.spam_report",
        t.t("Reported a message as spam or not spam"),
    );
    map.insert("webmail.vacation.updated", t.t("Updated a vacation reply"));
    map.insert(
        "whmcs.provision.change_package",
        t.t("«WHMCS» changed an account package"),
    );
    map.insert("whmcs.provision.create", t.t("«WHMCS» created an account"));
    map.insert("whmcs.provision.refused", t.t("Refused a «WHMCS» call"));
    map.insert(
        "whmcs.provision.suspend",
        t.t("«WHMCS» suspended an account"),
    );
    map.insert(
        "whmcs.provision.terminate",
        t.t("«WHMCS» terminated an account"),
    );
    map.insert("whmcs.provision.test", t.t("«WHMCS» tested the connection"));
    map.insert(
        "whmcs.provision.unsuspend",
        t.t("«WHMCS» unsuspended an account"),
    );
    map.insert("whmcs.settings.updated", t.t("Updated «WHMCS» settings"));
    map.insert(
        "whmcs.token.rotated",
        t.t("Created a new «WHMCS» API token"),
    );
    map
}
