import type { SurfaceRouteManifest } from '../../lib/types.ts'

export const xmailManifest: SurfaceRouteManifest = {
  "surface": "xmail",
  "sections": [
    {
      "id": "mail",
      "name": "Mail",
      "icon": "Inbox",
      "pages": [
        {
          "id": "inbox",
          "name": "Inbox",
          "route": "/mail/inbox",
          "template": "custom",
          "primaryAction": "Compose",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xmail.inbox"
        },
        {
          "id": "compose",
          "name": "Compose",
          "route": "/mail/compose",
          "template": "editor",
          "primaryAction": "Send",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xmail.compose"
        },
        {
          "id": "folders",
          "name": "Folders",
          "route": "/mail/folders",
          "template": "list",
          "primaryAction": "Create folder",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xmail.folders"
        },
        {
          "id": "mail-later",
          "name": "Mailbox utilities",
          "route": "/mail/later",
          "template": "list",
          "primaryAction": null,
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xmail.mail-later"
        }
      ]
    },
    {
      "id": "calendar-contacts",
      "name": "Calendar & contacts",
      "icon": "CalendarDays",
      "pages": [
        {
          "id": "calendar",
          "name": "Calendar",
          "route": "/mail/calendar",
          "template": "custom",
          "primaryAction": "New event",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xmail.calendar"
        },
        {
          "id": "contacts",
          "name": "Contacts",
          "route": "/mail/contacts",
          "template": "list",
          "primaryAction": "Add contact",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xmail.contacts"
        },
        {
          "id": "calendar-contact-settings",
          "name": "Calendars & address books",
          "route": "/mail/settings/calendars",
          "template": "settings",
          "primaryAction": "Create calendar",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xmail.calendar-contact-settings"
        }
      ]
    },
    {
      "id": "rules-spam",
      "name": "Rules & spam",
      "icon": "ListFilter",
      "pages": [
        {
          "id": "filters",
          "name": "Email filters",
          "route": "/mail/settings/filters",
          "template": "list",
          "primaryAction": "Create filter",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xmail.filters"
        },
        {
          "id": "spam",
          "name": "Spam filters",
          "route": "/mail/settings/spam",
          "template": "settings",
          "primaryAction": "Save",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xmail.spam"
        },
        {
          "id": "autoresponder",
          "name": "Autoresponder",
          "route": "/mail/settings/autoresponder",
          "template": "settings",
          "primaryAction": "Save",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xmail.autoresponder"
        },
        {
          "id": "forwarders",
          "name": "Forwarders",
          "route": "/mail/settings/forwarders",
          "template": "list",
          "primaryAction": "Add forwarder",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xmail.forwarders"
        }
      ]
    },
    {
      "id": "mailbox",
      "name": "Mailbox",
      "icon": "HardDrive",
      "pages": [
        {
          "id": "overview",
          "name": "Overview",
          "route": "/mail/overview",
          "template": "dashboard",
          "primaryAction": null,
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xmail.overview"
        },
        {
          "id": "disk-usage",
          "name": "Disk usage",
          "route": "/mail/tools/disk-usage",
          "template": "list",
          "primaryAction": "Clean up",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xmail.disk-usage"
        },
        {
          "id": "connect-devices",
          "name": "Connect devices",
          "route": "/mail/tools/connect-devices",
          "template": "custom",
          "primaryAction": "Download setup file",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xmail.connect-devices"
        },
        {
          "id": "track-delivery",
          "name": "Track delivery",
          "route": "/mail/tools/track-delivery",
          "template": "log",
          "primaryAction": null,
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xmail.track-delivery"
        },
        {
          "id": "mailing-lists",
          "name": "Mailing lists",
          "route": "/mail/tools/mailing-lists",
          "template": "list",
          "primaryAction": null,
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xmail.mailing-lists"
        }
      ]
    },
    {
      "id": "account",
      "name": "Account",
      "icon": "UserCog",
      "pages": [
        {
          "id": "preferences",
          "name": "Preferences",
          "route": "/mail/settings/preferences",
          "template": "settings",
          "primaryAction": "Save",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xmail.preferences"
        },
        {
          "id": "identities",
          "name": "Identities & signatures",
          "route": "/mail/settings/identities",
          "template": "list",
          "primaryAction": "Add identity",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xmail.identities"
        },
        {
          "id": "security",
          "name": "Password & security",
          "route": "/mail/settings/security",
          "template": "settings",
          "primaryAction": "Change password",
          "roles": [
            "owner"
          ],
          "disposition": "verified",
          "summaryKey": "nav.pages.xmail.security"
        }
      ]
    }
  ],
  "aliases": [
    {
      "route": "/mail/sent",
      "parentRoute": "/mail/inbox"
    },
    {
      "route": "/mail/drafts",
      "parentRoute": "/mail/inbox"
    },
    {
      "route": "/mail/trash",
      "parentRoute": "/mail/inbox"
    },
    {
      "route": "/mail/search",
      "parentRoute": "/mail/inbox"
    }
  ]
} as const
