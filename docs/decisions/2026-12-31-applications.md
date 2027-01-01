# WordPress and applications

Date: 2026-12-31. Scope: the management of WordPress, copies of a site, and every application the panel can install. This
replaces the signed catalog of file bundles, the container catalog and the six applications that were written in the code.

## Applications are signed descriptions

One file, the application index, describes every application, those of sites and those of containers. It is signed with
Ed25519 over the domain `xpanel-application-index-v1`. The agent reads it once a day, accepts only a signature of a trusted
key and never an index older than the last accepted one, and keeps it in its own folder. A server without a way out takes
the same file by hand (xWHM → *App catalog* → *Import a file*).

A description holds no program of ours that runs as root and no shell line. An application of a site names the maker's own
archives with their SHA-256, the PHP it needs, where its version stands and the steps of its installation and update. An
application of containers names its images by digest, never by tag. So one index is the same application on every server. An
application that needs a newer panel, or says something this panel does not understand, is left out and the others stay.

The descriptions are made in a repository of their own, whose runner installs each application, signs in to it, writes to
it, backs it up, updates it, restores it and removes it. One that fails its check is left out of the next index.

**Why not bundles of our own.** The former catalog held repacked files, which somebody had to build and host for each
version, and it could not run the installer of an application. No application was ever published in it.

## An application in a site

Every step runs as the account, in its slice, with the site's PHP; root never writes in a home. A password reaches a step on
its standard input, never on a command line, and the panel saves none.

- The panel creates a database with a user of its own, and its record, before the work starts. When the installation fails,
  both are taken back, and the folder is as empty as before.
- An update makes a recovery copy of the files, the data folder and the database first. After it the panel opens the page the
  description names, and puts the copy back when the page does not answer as it should.
- A removal moves the database to the trash, where the usual retention holds, and removes the files the application lives in.
- An application whose public part is a folder of its own takes a whole site, and the site serves that folder.

## WordPress

WP-CLI (MIT) does the work, fetched on first use from its release and pinned by SHA-256. It runs as the account. The panel
reads versions, plugins, themes, people and health, and changes them in tracked jobs; an update keeps a recovery copy and
goes back when the site does not answer.

**Sign-in.** *Sign in* opens a dashboard without a password. The panel makes a grant that lasts 60 seconds, works once and is
bound to the person, their session and their browser. The browser takes it to `/.well-known/xpanel-sign-in` of the site in
the part of the address after `#`, which no server receives or logs. nginx hands that one location to the panel, which uses
the grant up and has WP-CLI make a WordPress session. No file is written into the site, and both ends are in the audit log.
It was tried with eight security and sign-in plugins switched on, among them one that asks for a second factor.

**Page cache.** A small plugin of our own (`mu-plugins`) tells the account's API socket which pages changed. The kernel names
the caller, so it holds no secret. The agent removes those entries of nginx, for sites of that account only.

**Object cache.** One action turns on the account's own Redis, installs the plugin Redis Object Cache (GPL-3.0) from
WordPress.org and points it at the account's socket. The plugin is no part of our package. The keys begin with the name of
the database, so a copy never reads the entries of its live site.

## Copies of a site

One engine makes a staging copy and an independent one. It has no limit of its own on files or size: the account's plan and
the disk are the limits. Files go from folder to folder as the account; databases go as one stream from the dump through a
rewriter into the new database, so nothing the size of the site is held in memory or written between them.

The rewriter changes the address and the folder of the old site in plain, JSON and URL-encoded text, and inside serialized
PHP, whose lengths it writes again at any depth. An address counts only at its border: `shop.example` never changes
`shop.example.org` or an e-mail address.

A push to the live site makes a recovery copy of the live files and databases first and puts it back when the push fails.
Orders and comments that came to the live site after the copy was made are replaced by a push; the panel says so before it.
