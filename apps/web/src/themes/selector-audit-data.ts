// Source-bound classifications for the core browser selector audit. Runtime rendering does not run the audit.
export type SelectorMethod = 'querySelector' | 'querySelectorAll' | 'closest' | 'matches' | 'getElementById'
export interface SelectorSiteReview {
  readonly line: number
  readonly column: number
  readonly method: SelectorMethod
  readonly argument: string
  readonly classification: string
  readonly controllers: readonly string[]
}
export interface SelectorSourceReview {
  readonly path: string
  /** SHA-256 of the UTF-8 source after CRLF is normalized to LF. */
  readonly sha256: string
  readonly sites: readonly SelectorSiteReview[]
}
export const SELECTOR_SOURCE_REVIEWS: readonly SelectorSourceReview[] = [
  {
    "path": "apps/web/src/account-api-tokens-client.ts",
    "sha256": "2ff49c9fe7003242fe0a9ceabc945d9610c1652b151837792e0f21d32b1eb6c9",
    "sites": [
      {
        "line": 55,
        "column": 95,
        "method": "querySelectorAll",
        "argument": "selector",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "account-api-tokens"
        ]
      },
      {
        "line": 117,
        "column": 43,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 118,
        "column": 43,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/account-backup-client.ts",
    "sha256": "71c8bf31164087a359078d2d6cbb85319045ef75e20a1bac497ead23373977e6",
    "sites": [
      {
        "line": 70,
        "column": 94,
        "method": "querySelector",
        "argument": "'[data-account-backup-' + key + ']'",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "account-backup"
        ]
      },
      {
        "line": 74,
        "column": 118,
        "method": "closest",
        "argument": "blocked",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/account-cron-client.ts",
    "sha256": "0dad426fddc414048e238f9e140c42f0d7f30683e2fb47d6c4da37f3f1c17253",
    "sites": [
      {
        "line": 98,
        "column": 135,
        "method": "querySelector",
        "argument": "'[data-cron-field=\"' + key + '\"]'",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "account-cron"
        ]
      },
      {
        "line": 99,
        "column": 94,
        "method": "querySelector",
        "argument": "'[data-cron-' + key + ']'",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "account-cron"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/account-database-insights-client.ts",
    "sha256": "b1bdd8fb0ae0aad76c0c0a7dc1fbfcbe99b04e96eb234ea134bc85ec1985fdc6",
    "sites": [
      {
        "line": 62,
        "column": 88,
        "method": "querySelector",
        "argument": "selector",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "account-database-insights"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/account-database-remote-client.ts",
    "sha256": "d42557e9517a1670adcab4b7eaede60f2619c3df4c19eeb7dc4faa255bddb79b",
    "sites": [
      {
        "line": 59,
        "column": 84,
        "method": "querySelector",
        "argument": "'[data-remote-' + name + ']'",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "account-database-remote"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/account-details-client.ts",
    "sha256": "b581a49063f951404f2a338945390a17517f0939d80e3d8a12d1bddafabdad53",
    "sites": [
      {
        "line": 9,
        "column": 59,
        "method": "querySelectorAll",
        "argument": "rootSelector",
        "classification": "literal-workspace-root-reference",
        "controllers": [
          "whm-account-details"
        ]
      },
      {
        "line": 13,
        "column": 91,
        "method": "querySelectorAll",
        "argument": "selector",
        "classification": "finite-owned-control-selector",
        "controllers": [
          "whm-account-details"
        ]
      },
      {
        "line": 13,
        "column": 130,
        "method": "closest",
        "argument": "rootSelector",
        "classification": "literal-owning-workspace-root-reference",
        "controllers": [
          "whm-account-details"
        ]
      },
      {
        "line": 49,
        "column": 34,
        "method": "querySelectorAll",
        "argument": "rootSelector",
        "classification": "literal-workspace-root-reference",
        "controllers": [
          "whm-account-details"
        ]
      },
      {
        "line": 52,
        "column": 29,
        "method": "closest",
        "argument": "rootSelector",
        "classification": "literal-owning-workspace-root-reference",
        "controllers": [
          "whm-account-details"
        ]
      },
      {
        "line": 52,
        "column": 73,
        "method": "closest",
        "argument": "rootSelector",
        "classification": "literal-owning-workspace-root-reference",
        "controllers": [
          "whm-account-details"
        ]
      },
      {
        "line": 52,
        "column": 119,
        "method": "closest",
        "argument": "rootSelector",
        "classification": "literal-owning-workspace-root-reference",
        "controllers": [
          "whm-account-details"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/account-dynamic-dns-client.ts",
    "sha256": "217d101a4dfe1c7952507dd13e53691ae06926212843ca7c31cc66f80ea32d9e",
    "sites": [
      {
        "line": 38,
        "column": 84,
        "method": "querySelector",
        "argument": "'[data-ddns-' + name + ']'",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "account-dynamic-dns"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/account-edge-client.ts",
    "sha256": "785836984fb15d69c66e65f23fdff229dfd04a2e0dbacbc0a3c6ddac47bbd4b6",
    "sites": [
      {
        "line": 63,
        "column": 108,
        "method": "closest",
        "argument": "blocked",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 115,
        "column": 107,
        "method": "closest",
        "argument": "blocked",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/account-filters-client.ts",
    "sha256": "c386259fa6645c0a9b3631e1f4ad3b9a3336258740ab38b9e9ec0b11622ddc22",
    "sites": [
      {
        "line": 72,
        "column": 72,
        "method": "closest",
        "argument": "blockedAncestor",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 114,
        "column": 38,
        "method": "closest",
        "argument": "blockedAncestor",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 240,
        "column": 77,
        "method": "querySelector",
        "argument": "'[data-'+key+'-field=\"'+name+'\"]'",
        "classification": "finite-nested-client-row",
        "controllers": [
          "account-filters"
        ]
      },
      {
        "line": 291,
        "column": 60,
        "method": "closest",
        "argument": "blockedAncestor",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 292,
        "column": 95,
        "method": "querySelector",
        "argument": "'[name=\"'+name+'\"]'",
        "classification": "finite-nested-named-form",
        "controllers": [
          "account-filters"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/account-forwarders-client.ts",
    "sha256": "7b4f22642639354cc42c4493e1ff8ad94aa8aca8c51c7fc45c5fc60b80b33360",
    "sites": [
      {
        "line": 76,
        "column": 52,
        "method": "querySelector",
        "argument": "`[data-${key}-status]`",
        "classification": "finite-nullable-section-key",
        "controllers": [
          "account-forwarders"
        ]
      },
      {
        "line": 81,
        "column": 72,
        "method": "closest",
        "argument": "unavailable",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 85,
        "column": 117,
        "method": "closest",
        "argument": "unavailable",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 291,
        "column": 59,
        "method": "querySelector",
        "argument": "`input[name=\"default-kind\"][value=\"${String(record?.kind ?? 'reject')}\"]`",
        "classification": "nullable-provider-row-lookup",
        "controllers": [
          "account-forwarders"
        ]
      },
      {
        "line": 299,
        "column": 60,
        "method": "querySelector",
        "argument": "`input[name=\"default-kind\"][value=\"${String(record?.kind ?? 'reject')}\"]`",
        "classification": "nullable-provider-row-lookup",
        "controllers": [
          "account-forwarders"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/account-gitweb-client.ts",
    "sha256": "b9d5342124a27a2facc9f43c5944e3872d9875028f4bc4431eec86a09da8e4d9",
    "sites": [
      {
        "line": 30,
        "column": 90,
        "method": "querySelector",
        "argument": "'[data-gitweb-' + key + ']'",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "account-gitweb"
        ]
      },
      {
        "line": 51,
        "column": 103,
        "method": "querySelector",
        "argument": "`[data-gitweb-fact=\"${key}\"]`",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "account-gitweb"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/account-htaccess-client.ts",
    "sha256": "d1b839e731ac3ebe34c35d72914cb2d52e1500aaadf45d0e64bf6b19c2a5cec8",
    "sites": [
      {
        "line": 125,
        "column": 113,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 126,
        "column": 94,
        "method": "querySelector",
        "argument": "'[data-htaccess-' + key + ']'",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "account-htaccess"
        ]
      },
      {
        "line": 161,
        "column": 57,
        "method": "querySelector",
        "argument": "'[data-htaccess-php-' + name + ']'",
        "classification": "finite-nullable-preview",
        "controllers": [
          "account-htaccess"
        ]
      },
      {
        "line": 161,
        "column": 133,
        "method": "querySelector",
        "argument": "'[data-htaccess-php-' + name + '-note]'",
        "classification": "finite-nullable-preview",
        "controllers": [
          "account-htaccess"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/account-leech-client.ts",
    "sha256": "b33d81d0a21e7cc8f3efbab69a6e485510f581fda62a667d4d53aeacaef83047",
    "sites": [
      {
        "line": 65,
        "column": 107,
        "method": "closest",
        "argument": "blocked",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/account-list.ts",
    "sha256": "eb73309670cf808e5f713b6881f6a99afb1f8ab00d2a516def4a12fb84dd01f4",
    "sites": [
      {
        "line": 48,
        "column": 94,
        "method": "querySelector",
        "argument": "selector",
        "classification": "finite-scoped-plan-preview",
        "controllers": [
          "create-account-plan-preview"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/account-logs-client.ts",
    "sha256": "4d5ec95bbc6df4b71879e2f2d61b61b7162d61a64b85fc63b24cff69c038d9b5",
    "sites": [
      {
        "line": 146,
        "column": 83,
        "method": "querySelector",
        "argument": "'[data-logs-' + key + ']'",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "account-logs"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/account-mailing-lists-client.ts",
    "sha256": "f9e1ec00d491420635eedfa773bea8ec9742eb315626a2108454671c2e8e9bf2",
    "sites": [
      {
        "line": 108,
        "column": 85,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/account-network-tools-client.ts",
    "sha256": "319ce7c7dcaa7262435584574e8aebb1b51818c0167b7651e0a51d2e4f9f1c04",
    "sites": [
      {
        "line": 57,
        "column": 83,
        "method": "querySelector",
        "argument": "'[data-nettools-' + key + ']'",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "account-network-tools"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/account-password-client.ts",
    "sha256": "ce34be3d26ecd2e41035a7613b3e3d647d9e193f97ef9a5bc89588c13692b4c7",
    "sites": [
      {
        "line": 13,
        "column": 105,
        "method": "querySelectorAll",
        "argument": "selector",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "account-password"
        ]
      },
      {
        "line": 54,
        "column": 24,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/account-pgp-client.ts",
    "sha256": "2528ee6c0a5dbb2087075ae5c7d1223720dd4dc248657d891ca0eb66f40d7585",
    "sites": [
      {
        "line": 28,
        "column": 86,
        "method": "querySelector",
        "argument": "selector",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "account-pgp"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/account-quarantine-client.ts",
    "sha256": "a2928b96ca0595c89a4f66c8237462d276d70706719b0a954703a3cd7016ee4c",
    "sites": [
      {
        "line": 30,
        "column": 95,
        "method": "querySelector",
        "argument": "'[data-quarantine-' + name + ']'",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "account-quarantine"
        ]
      },
      {
        "line": 40,
        "column": 85,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 59,
        "column": 53,
        "method": "querySelector",
        "argument": "'[data-quarantine-' + name + ']'",
        "classification": "nullable-optional-fact-helper",
        "controllers": [
          "account-quarantine"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/account-reverse-proxy-client.ts",
    "sha256": "1ab5c20073376928729988e424c07d100eda0ce1a65df98f92db5386647a1b8b",
    "sites": [
      {
        "line": 75,
        "column": 83,
        "method": "querySelector",
        "argument": "'[data-rp-' + key + ']'",
        "classification": "finite-required-controls",
        "controllers": [
          "account-reverse-proxy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/account-runtime-client.ts",
    "sha256": "7d9581e4ebfa6d513430759c0f747c88e3bd988fa09dcd57bf9032aad8cd828e",
    "sites": [
      {
        "line": 20,
        "column": 68,
        "method": "querySelectorAll",
        "argument": "`template[data-xp-template=\"${name}\"]`",
        "classification": "finite-owned-client-template",
        "controllers": [
          "account-runtime"
        ]
      },
      {
        "line": 42,
        "column": 92,
        "method": "querySelector",
        "argument": "selector",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "account-runtime"
        ]
      },
      {
        "line": 50,
        "column": 109,
        "method": "querySelector",
        "argument": "'[data-runtime-input=\"' + key + '\"]'",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "account-runtime"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/account-sessions-client.ts",
    "sha256": "e22022e420950f7ae6d762c6dda49217fd65e465539146be37e4aa3521c65c5f",
    "sites": [
      {
        "line": 74,
        "column": 71,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/account-site-publisher-client.ts",
    "sha256": "4246e80b777d37d31f5bc4cb0ac404c8a2ccc4385a2b0cb1dfddf5f044035c78",
    "sites": [
      {
        "line": 66,
        "column": 124,
        "method": "querySelector",
        "argument": "'[data-sitepub-' + name + ']'",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "account-site-publisher"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/account-site-settings-client.ts",
    "sha256": "1551c6b9bc2ad7c0abd551369db469d9729f15261b2ad52e02b9f48af3b2929e",
    "sites": [
      {
        "line": 62,
        "column": 83,
        "method": "querySelector",
        "argument": "'[data-site-' + key + ']'",
        "classification": "finite-required-controls",
        "controllers": [
          "account-site-settings"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/account-spam-client.ts",
    "sha256": "4b33b7be93038cfd31e5cbae298abe1d5e0e3db205a189de55eb0ea11b268e82",
    "sites": [
      {
        "line": 118,
        "column": 84,
        "method": "querySelector",
        "argument": "selector",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "account-spam"
        ]
      },
      {
        "line": 119,
        "column": 77,
        "method": "querySelector",
        "argument": "'[data-spam-score=\"' + id + '\"]'",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "account-spam"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/account-ssh-client.ts",
    "sha256": "489e936ada390721ec3665a11f2b0d4acb85c4c7d906ab487fbbca71ce6e02cd",
    "sites": [
      {
        "line": 61,
        "column": 83,
        "method": "querySelector",
        "argument": "'[data-ssh-' + key + ']'",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "account-ssh"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/account-ssl-client.ts",
    "sha256": "753b46ce3dcfce0d79591ca1fe3ddd533d93d77674046e68bfc4e9a7911b30d3",
    "sites": [
      {
        "line": 44,
        "column": 86,
        "method": "querySelector",
        "argument": "'[data-account-ssl-' + key + ']'",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "account-ssl"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/account-virus-scan-client.ts",
    "sha256": "b9070e96e613a1c91efcff497ffa26220931a6dce06c0b9b7cecc083383df4a8",
    "sites": [
      {
        "line": 63,
        "column": 83,
        "method": "querySelector",
        "argument": "'[data-vscan-' + key + ']'",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "account-virus-scan"
        ]
      },
      {
        "line": 94,
        "column": 54,
        "method": "querySelector",
        "argument": "`[data-vscan-kpi=\"${key}\"]`",
        "classification": "finite-nullable-page-presentation",
        "controllers": [
          "account-virus-scan"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/account-web-directives-client.ts",
    "sha256": "a6df93c03a3b34fba3fa40a617e58686d547e313961ac096aa5258e6ea527c9e",
    "sites": [
      {
        "line": 161,
        "column": 88,
        "method": "querySelector",
        "argument": "selector",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "account-web-directives"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/acct-backup-runs-client.ts",
    "sha256": "3c7335844fb0de98e54d0fc850b33bcf69467d90ea4c03b9efced52d7783dd73",
    "sites": [
      {
        "line": 109,
        "column": 88,
        "method": "querySelector",
        "argument": "selector",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "acct-backup-runs"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/acct-convert-addon-client.ts",
    "sha256": "8760cd4108637c618b3f2685185a22757e4429b4f347e35737e14f6c0823d5fe",
    "sites": [
      {
        "line": 64,
        "column": 81,
        "method": "querySelector",
        "argument": "selector",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "acct-convert-addon"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/acct-enhancements-client.ts",
    "sha256": "d0055390e6f2ade1a3db92268b452318ea8cc14c2f1e99581437c937fa6c4495",
    "sites": [
      {
        "line": 67,
        "column": 90,
        "method": "querySelector",
        "argument": "selector",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "acct-enhancements"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/acct-restore-client.ts",
    "sha256": "d92375bd22d28d10b73385bc5bbd40dcd5fb498545c4f858efef33d485d79f63",
    "sites": [
      {
        "line": 89,
        "column": 91,
        "method": "querySelector",
        "argument": "'[data-restore-more-' + name + ']'",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "acct-restore"
        ]
      },
      {
        "line": 116,
        "column": 87,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/acct-staging-client.ts",
    "sha256": "e26543545eb8f9aded8a390993cccd915265ffde23a0c992a194a79d7e33d07a",
    "sites": [
      {
        "line": 56,
        "column": 91,
        "method": "querySelector",
        "argument": "'[data-staging-' + name + ']'",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "acct-staging"
        ]
      },
      {
        "line": 71,
        "column": 162,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/acct-team-client.ts",
    "sha256": "bf5f69cc2d3e5deb44fbc4306add4bcb6ec2c4a10ad74a1e0e5dd3e3c78d8558",
    "sites": [
      {
        "line": 68,
        "column": 90,
        "method": "querySelector",
        "argument": "selector",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "acct-team"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/acct-templates-client.ts",
    "sha256": "e5b31602911c99a1f14421d97b4cdf09df237572bd88f3e62f6b6bf3513af9e2",
    "sites": [
      {
        "line": 44,
        "column": 90,
        "method": "querySelector",
        "argument": "selector",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "acct-templates"
        ]
      },
      {
        "line": 55,
        "column": 117,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/approved-host-services-client.ts",
    "sha256": "28152e246fc4149ebc038ad1400a7ed3ea43d32216881b5e33107f5bddbc2659",
    "sites": [
      {
        "line": 18,
        "column": 50,
        "method": "querySelectorAll",
        "argument": "selector",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "approved-host-services"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/board-port/account-announcements-banner-client.ts",
    "sha256": "bcbe8d4246b05ba033e2b4777c11c31379dacee1a3fc2de05e6a5cee9911dcd4",
    "sites": [
      {
        "line": 105,
        "column": 51,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 109,
        "column": 93,
        "method": "querySelectorAll",
        "argument": "selector",
        "classification": "finite-source-classified",
        "controllers": [
          "account-announcements-owned-root"
        ]
      },
      {
        "line": 125,
        "column": 45,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 138,
        "column": 134,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 154,
        "column": 154,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 165,
        "column": 47,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/board-port/approved-xwhm-table-filters.ts",
    "sha256": "14682ba6107853885cc295c64589c11b6f727aa63e9c27601abc0b10e90d9756",
    "sites": [
      {
        "line": 50,
        "column": 100,
        "method": "querySelectorAll",
        "argument": "selector",
        "classification": "finite-forwarded-filter-controls",
        "controllers": [
          "approved-whm-domain-table-filters"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/board-port/xmail-inbox.ts",
    "sha256": "186d9a607055f3f65232230522e7d787fcbcc969b2fa97ea006ea0f297454834",
    "sites": [
      {
        "line": 435,
        "column": 44,
        "method": "querySelector",
        "argument": "'[data-reading-id=\"' + id + '\"]'",
        "classification": "optional-keyed-runtime-or-provider-count-lookup",
        "controllers": [
          "mail-inbox-reading-projections"
        ]
      },
      {
        "line": 439,
        "column": 45,
        "method": "querySelector",
        "argument": "'[data-mail-open=\"' + id + '\"]'",
        "classification": "optional-keyed-runtime-or-provider-count-lookup",
        "controllers": [
          "mail-inbox-reading-projections"
        ]
      },
      {
        "line": 451,
        "column": 44,
        "method": "querySelector",
        "argument": "selector",
        "classification": "keyed-optional-runtime-reading-projection",
        "controllers": [
          "mail-inbox-reading-projections"
        ]
      },
      {
        "line": 667,
        "column": 53,
        "method": "querySelector",
        "argument": "'[data-mail-open=\"' + id + '\"]'",
        "classification": "optional-keyed-runtime-or-provider-count-lookup",
        "controllers": [
          "mail-inbox-reading-projections"
        ]
      },
      {
        "line": 670,
        "column": 61,
        "method": "querySelector",
        "argument": "'[data-reading-id=\"' + id + '\"]'",
        "classification": "optional-keyed-runtime-or-provider-count-lookup",
        "controllers": [
          "mail-inbox-reading-projections"
        ]
      },
      {
        "line": 804,
        "column": 53,
        "method": "querySelector",
        "argument": "'[data-mail-open=\"' + id + '\"]'",
        "classification": "optional-keyed-runtime-or-provider-count-lookup",
        "controllers": [
          "mail-inbox-reading-projections"
        ]
      },
      {
        "line": 807,
        "column": 57,
        "method": "querySelector",
        "argument": "'[data-reading-id=\"' + id + '\"]'",
        "classification": "optional-keyed-runtime-or-provider-count-lookup",
        "controllers": [
          "mail-inbox-reading-projections"
        ]
      },
      {
        "line": 808,
        "column": 56,
        "method": "querySelector",
        "argument": "'[data-reading-id=\"' + id + '\"]'",
        "classification": "optional-keyed-runtime-or-provider-count-lookup",
        "controllers": [
          "mail-inbox-reading-projections"
        ]
      },
      {
        "line": 825,
        "column": 50,
        "method": "querySelector",
        "argument": "'[data-mail-count=\"' + counts[c].getAttribute('data-mail-count') + '\"]'",
        "classification": "optional-keyed-runtime-or-provider-count-lookup",
        "controllers": [
          "mail-inbox-reading-projections"
        ]
      },
      {
        "line": 832,
        "column": 32,
        "method": "querySelector",
        "argument": "'[data-mail-count=\"' + observedCounts[n].getAttribute('data-mail-count') + '\"]'",
        "classification": "optional-keyed-runtime-or-provider-count-lookup",
        "controllers": [
          "mail-inbox-reading-projections"
        ]
      },
      {
        "line": 839,
        "column": 53,
        "method": "querySelector",
        "argument": "'[data-mail-open=\"' + focus + '\"]'",
        "classification": "optional-keyed-runtime-or-provider-count-lookup",
        "controllers": [
          "mail-inbox-reading-projections"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/board-port/xpanel-home.ts",
    "sha256": "4f60ef3df8ace62cadeb6904379668fa3800d16c8a04a2170ded6991caf42c6c",
    "sites": [
      {
        "line": 1088,
        "column": 41,
        "method": "getElementById",
        "argument": "inputId",
        "classification": "source-classified",
        "controllers": [
          "home-desktop-filter-ids",
          "home-phone-filter-ids"
        ]
      },
      {
        "line": 1089,
        "column": 49,
        "method": "getElementById",
        "argument": "peerId",
        "classification": "source-classified",
        "controllers": [
          "home-desktop-filter-ids",
          "home-phone-filter-ids"
        ]
      },
      {
        "line": 1090,
        "column": 41,
        "method": "getElementById",
        "argument": "countId",
        "classification": "source-classified",
        "controllers": [
          "home-desktop-filter-ids",
          "home-phone-filter-ids"
        ]
      },
      {
        "line": 1091,
        "column": 39,
        "method": "querySelector",
        "argument": "rootSel",
        "classification": "finite-forwarded-root-and-filter-id",
        "controllers": [
          "panel-home-desktop-filter",
          "panel-home-phone-filter"
        ]
      },
      {
        "line": 1204,
        "column": 64,
        "method": "querySelectorAll",
        "argument": "homeFocusSelector",
        "classification": "literal-focus-policy-forwarding",
        "controllers": [
          "panel-home-desktop-filter",
          "panel-home-phone-filter"
        ]
      },
      {
        "line": 1322,
        "column": 43,
        "method": "getElementById",
        "argument": "button.getAttribute('aria-controls') || ''",
        "classification": "source-classified",
        "controllers": [
          "home-group-controls-relation"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/client-templates.ts",
    "sha256": "1384ace7b9ea8fc2fbaa3528affb7ed08446298e6f0010ba60dd81ec2c030d95",
    "sites": [
      {
        "line": 6,
        "column": 62,
        "method": "querySelectorAll",
        "argument": "`template[data-xp-template=\"${name}\"]`",
        "classification": "validated-workspace-template-lookup",
        "controllers": [
          "account-backup",
          "account-cron",
          "account-database-insights",
          "account-database-remote",
          "account-dynamic-dns",
          "account-filters",
          "account-forwarders",
          "account-forwarders:variants:1",
          "account-forwarders:variants:2",
          "account-git",
          "account-htaccess",
          "account-logs",
          "account-mailing-lists",
          "account-network-tools",
          "account-packages",
          "account-pgp",
          "account-quarantine",
          "account-reverse-proxy",
          "account-sessions",
          "account-site-publisher",
          "account-ssh",
          "account-ssl",
          "account-virus-scan",
          "account-web-directives",
          "acct-backup-runs",
          "acct-convert-addon",
          "acct-enhancements",
          "acct-restore",
          "acct-staging",
          "acct-team",
          "acct-templates",
          "acct-transfer-credentials",
          "approved-host-services",
          "database-workspace",
          "db-engines",
          "directory-privacy",
          "domain-create-fields",
          "domain-workspace-buttons",
          "file-workspace-browse",
          "file-workspace-trash",
          "handoff-mailbox-select-id",
          "mail-attachments-mounted-reading-root",
          "mail-attachments-root",
          "mail-calendar-controls",
          "mail-calendar-day-focus",
          "mail-calendar-view-controls",
          "mail-compose-attachments-root",
          "mail-contacts-buttons",
          "mail-contacts-fields",
          "mail-contacts-tools-root",
          "mail-folder-facts",
          "mail-folder-template-projections",
          "mail-identities-root",
          "mail-mailbox-forwarders-root",
          "mail-mailing-lists-root",
          "mail-preferences-selects",
          "mail-search-detail-fields",
          "mail-track-facts",
          "mail-vacation-buttons",
          "mail-vacation-fields",
          "mailx-archive-facts",
          "mailx-collections-controls",
          "mailx-list-delivery-facts",
          "mailx-spam-delivery-facts",
          "ops-file-sharing-dynamic-48",
          "ops-file-sharing-dynamic-57",
          "ops-integrations-dynamic-48",
          "ops-integrations-dynamic-56",
          "ops-nodes-dynamic-36",
          "ops-nodes-dynamic-37",
          "ops-nodes-dynamic-47",
          "site-health",
          "sw-addon-services",
          "sw-app-projects",
          "sw-containers-dynamic-114",
          "sw-containers-list",
          "sw-deployments-dynamic-43",
          "sw-optimize-dynamic-18",
          "whm-account-health-dynamic-224",
          "whm-account-health-dynamic-266",
          "whm-account-health-dynamic-71",
          "whm-announcements-forwarded",
          "whm-backup-destinations-dynamic-43",
          "whm-backup-files-dynamic-80",
          "whm-backups-dynamic-104",
          "whm-backups-dynamic-105",
          "whm-backups-dynamic-106",
          "whm-backups-dynamic-371",
          "whm-backups-forwarded",
          "whm-composer-dynamic-29",
          "whm-database-tuning-dynamic-87",
          "whm-databases-dynamic-136",
          "whm-databases-dynamic-143",
          "whm-developer-forwarded",
          "whm-dns-dynamic-23",
          "whm-dns-tools-dynamic-166",
          "whm-dns-tools-forwarded",
          "whm-firewall-dynamic-117",
          "whm-firewall-dynamic-164",
          "whm-firewall-dynamic-172",
          "whm-firewall-dynamic-175",
          "whm-ips",
          "whm-jobs-dynamic-119",
          "whm-jobs-forwarded",
          "whm-local-archives",
          "whm-mail-log-dynamic-118",
          "whm-mail-log-dynamic-192",
          "whm-mail-quality-dynamic-109",
          "whm-mail-queue-dynamic-58",
          "whm-mail-queue-dynamic-92",
          "whm-mail-server-dynamic-107",
          "whm-mail-server-dynamic-121",
          "whm-mailbox-maintenance-forwarded",
          "whm-monitoring-alerts-dynamic-112",
          "whm-monitoring-alerts-dynamic-119",
          "whm-monitoring-alerts-dynamic-128",
          "whm-monitoring-dynamic-118",
          "whm-monitoring-dynamic-340",
          "whm-panel-data",
          "whm-panel-notifications-dynamic-71",
          "whm-panel-notifications-forwarded",
          "whm-panel-tokens-forwarded",
          "whm-repair-dynamic-84",
          "whm-server-health-dynamic-116",
          "whm-server-health-dynamic-299",
          "whm-service-manager-forwarded",
          "whm-software-center-forwarded",
          "whm-ssl-dynamic-75",
          "whm-ssl-install-dynamic-108",
          "whm-ssl-observations-forwarded",
          "whm-support-dynamic-134",
          "whm-support-dynamic-93",
          "whm-support-dynamic-96",
          "whm-support-forwarded",
          "whm-transfer-dynamic-213",
          "whm-transfer-dynamic-28",
          "whm-transfer-dynamic-29",
          "whm-transfer-import-projections",
          "whm-updates-dynamic-58",
          "whm-updates-dynamic-83",
          "zone-editor"
        ]
      },
      {
        "line": 15,
        "column": 37,
        "method": "matches",
        "argument": "selector",
        "classification": "validated-unique-clone-slot",
        "controllers": [
          "account-backup",
          "account-cron",
          "account-database-insights",
          "account-database-remote",
          "account-dynamic-dns",
          "account-filters",
          "account-forwarders",
          "account-forwarders:variants:1",
          "account-forwarders:variants:2",
          "account-git",
          "account-htaccess",
          "account-logs",
          "account-mailing-lists",
          "account-network-tools",
          "account-packages",
          "account-pgp",
          "account-quarantine",
          "account-reverse-proxy",
          "account-runtime",
          "account-sessions",
          "account-site-publisher",
          "account-ssh",
          "account-ssl",
          "account-virus-scan",
          "account-web-directives",
          "acct-backup-runs",
          "acct-convert-addon",
          "acct-enhancements",
          "acct-restore",
          "acct-staging",
          "acct-team",
          "acct-templates",
          "acct-transfer-credentials",
          "approved-host-services",
          "database-workspace",
          "db-engines",
          "directory-privacy",
          "domain-create-fields",
          "domain-workspace-buttons",
          "file-workspace-browse",
          "file-workspace-trash",
          "handoff-mailbox-select-id",
          "mail-attachments-mounted-reading-root",
          "mail-attachments-root",
          "mail-calendar-controls",
          "mail-calendar-day-focus",
          "mail-calendar-view-controls",
          "mail-compose-attachments-root",
          "mail-contacts-buttons",
          "mail-contacts-fields",
          "mail-contacts-tools-root",
          "mail-folder-facts",
          "mail-folder-template-projections",
          "mail-identities-root",
          "mail-mailbox-forwarders-root",
          "mail-mailing-lists-root",
          "mail-preferences-selects",
          "mail-search-detail-fields",
          "mail-track-facts",
          "mail-vacation-buttons",
          "mail-vacation-fields",
          "mailx-archive-facts",
          "mailx-collections-controls",
          "mailx-list-delivery-facts",
          "mailx-spam-delivery-facts",
          "ops-file-sharing-dynamic-48",
          "ops-file-sharing-dynamic-57",
          "ops-integrations-dynamic-48",
          "ops-integrations-dynamic-56",
          "ops-nodes-dynamic-36",
          "ops-nodes-dynamic-37",
          "ops-nodes-dynamic-47",
          "site-health",
          "sw-addon-services",
          "sw-app-projects",
          "sw-containers-dynamic-114",
          "sw-containers-list",
          "sw-deployments-dynamic-43",
          "sw-optimize-dynamic-18",
          "whm-account-health-dynamic-224",
          "whm-account-health-dynamic-266",
          "whm-account-health-dynamic-71",
          "whm-announcements-forwarded",
          "whm-backup-destinations-dynamic-43",
          "whm-backup-files-dynamic-80",
          "whm-backups-dynamic-104",
          "whm-backups-dynamic-105",
          "whm-backups-dynamic-106",
          "whm-backups-dynamic-371",
          "whm-backups-forwarded",
          "whm-composer-dynamic-29",
          "whm-database-tuning-dynamic-87",
          "whm-databases-dynamic-136",
          "whm-databases-dynamic-143",
          "whm-developer-forwarded",
          "whm-dns-dynamic-23",
          "whm-dns-tools-dynamic-166",
          "whm-dns-tools-forwarded",
          "whm-firewall-dynamic-117",
          "whm-firewall-dynamic-164",
          "whm-firewall-dynamic-172",
          "whm-firewall-dynamic-175",
          "whm-ips",
          "whm-jobs-dynamic-119",
          "whm-jobs-forwarded",
          "whm-local-archives",
          "whm-mail-log-dynamic-118",
          "whm-mail-log-dynamic-192",
          "whm-mail-quality-dynamic-109",
          "whm-mail-queue-dynamic-58",
          "whm-mail-queue-dynamic-92",
          "whm-mail-server-dynamic-107",
          "whm-mail-server-dynamic-121",
          "whm-mailbox-maintenance-forwarded",
          "whm-monitoring-alerts-dynamic-112",
          "whm-monitoring-alerts-dynamic-119",
          "whm-monitoring-alerts-dynamic-128",
          "whm-monitoring-dynamic-118",
          "whm-monitoring-dynamic-340",
          "whm-panel-data",
          "whm-panel-notifications-dynamic-71",
          "whm-panel-notifications-forwarded",
          "whm-panel-tokens-forwarded",
          "whm-repair-dynamic-84",
          "whm-server-health-dynamic-116",
          "whm-server-health-dynamic-299",
          "whm-service-manager-forwarded",
          "whm-software-center-forwarded",
          "whm-ssl-dynamic-75",
          "whm-ssl-install-dynamic-108",
          "whm-ssl-observations-forwarded",
          "whm-support-dynamic-134",
          "whm-support-dynamic-93",
          "whm-support-dynamic-96",
          "whm-support-forwarded",
          "whm-transfer-dynamic-213",
          "whm-transfer-dynamic-28",
          "whm-transfer-dynamic-29",
          "whm-transfer-import-projections",
          "whm-updates-dynamic-58",
          "whm-updates-dynamic-83",
          "zone-editor"
        ]
      },
      {
        "line": 15,
        "column": 101,
        "method": "querySelectorAll",
        "argument": "selector",
        "classification": "validated-unique-clone-slot",
        "controllers": [
          "account-backup",
          "account-cron",
          "account-database-insights",
          "account-database-remote",
          "account-dynamic-dns",
          "account-filters",
          "account-forwarders",
          "account-forwarders:variants:1",
          "account-forwarders:variants:2",
          "account-git",
          "account-htaccess",
          "account-logs",
          "account-mailing-lists",
          "account-network-tools",
          "account-packages",
          "account-pgp",
          "account-quarantine",
          "account-reverse-proxy",
          "account-runtime",
          "account-sessions",
          "account-site-publisher",
          "account-ssh",
          "account-ssl",
          "account-virus-scan",
          "account-web-directives",
          "acct-backup-runs",
          "acct-convert-addon",
          "acct-enhancements",
          "acct-restore",
          "acct-staging",
          "acct-team",
          "acct-templates",
          "acct-transfer-credentials",
          "approved-host-services",
          "database-workspace",
          "db-engines",
          "directory-privacy",
          "domain-create-fields",
          "domain-workspace-buttons",
          "file-workspace-browse",
          "file-workspace-trash",
          "handoff-mailbox-select-id",
          "mail-attachments-mounted-reading-root",
          "mail-attachments-root",
          "mail-calendar-controls",
          "mail-calendar-day-focus",
          "mail-calendar-view-controls",
          "mail-compose-attachments-root",
          "mail-contacts-buttons",
          "mail-contacts-fields",
          "mail-contacts-tools-root",
          "mail-folder-facts",
          "mail-folder-template-projections",
          "mail-identities-root",
          "mail-mailbox-forwarders-root",
          "mail-mailing-lists-root",
          "mail-preferences-selects",
          "mail-search-detail-fields",
          "mail-track-facts",
          "mail-vacation-buttons",
          "mail-vacation-fields",
          "mailx-archive-facts",
          "mailx-collections-controls",
          "mailx-list-delivery-facts",
          "mailx-spam-delivery-facts",
          "ops-file-sharing-dynamic-48",
          "ops-file-sharing-dynamic-57",
          "ops-integrations-dynamic-48",
          "ops-integrations-dynamic-56",
          "ops-nodes-dynamic-36",
          "ops-nodes-dynamic-37",
          "ops-nodes-dynamic-47",
          "site-health",
          "sw-addon-services",
          "sw-app-projects",
          "sw-containers-dynamic-114",
          "sw-containers-list",
          "sw-deployments-dynamic-43",
          "sw-optimize-dynamic-18",
          "whm-account-health-dynamic-224",
          "whm-account-health-dynamic-266",
          "whm-account-health-dynamic-71",
          "whm-announcements-forwarded",
          "whm-backup-destinations-dynamic-43",
          "whm-backup-files-dynamic-80",
          "whm-backups-dynamic-104",
          "whm-backups-dynamic-105",
          "whm-backups-dynamic-106",
          "whm-backups-dynamic-371",
          "whm-backups-forwarded",
          "whm-composer-dynamic-29",
          "whm-database-tuning-dynamic-87",
          "whm-databases-dynamic-136",
          "whm-databases-dynamic-143",
          "whm-developer-forwarded",
          "whm-dns-dynamic-23",
          "whm-dns-tools-dynamic-166",
          "whm-dns-tools-forwarded",
          "whm-firewall-dynamic-117",
          "whm-firewall-dynamic-164",
          "whm-firewall-dynamic-172",
          "whm-firewall-dynamic-175",
          "whm-ips",
          "whm-jobs-dynamic-119",
          "whm-jobs-forwarded",
          "whm-local-archives",
          "whm-mail-log-dynamic-118",
          "whm-mail-log-dynamic-192",
          "whm-mail-quality-dynamic-109",
          "whm-mail-queue-dynamic-58",
          "whm-mail-queue-dynamic-92",
          "whm-mail-server-dynamic-107",
          "whm-mail-server-dynamic-121",
          "whm-mailbox-maintenance-forwarded",
          "whm-monitoring-alerts-dynamic-112",
          "whm-monitoring-alerts-dynamic-119",
          "whm-monitoring-alerts-dynamic-128",
          "whm-monitoring-dynamic-118",
          "whm-monitoring-dynamic-340",
          "whm-panel-data",
          "whm-panel-notifications-dynamic-71",
          "whm-panel-notifications-forwarded",
          "whm-panel-tokens-forwarded",
          "whm-repair-dynamic-84",
          "whm-server-health-dynamic-116",
          "whm-server-health-dynamic-299",
          "whm-service-manager-forwarded",
          "whm-software-center-forwarded",
          "whm-ssl-dynamic-75",
          "whm-ssl-install-dynamic-108",
          "whm-ssl-observations-forwarded",
          "whm-support-dynamic-134",
          "whm-support-dynamic-93",
          "whm-support-dynamic-96",
          "whm-support-forwarded",
          "whm-transfer-dynamic-213",
          "whm-transfer-dynamic-28",
          "whm-transfer-dynamic-29",
          "whm-transfer-import-projections",
          "whm-updates-dynamic-58",
          "whm-updates-dynamic-83",
          "zone-editor"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/command-palette-client.ts",
    "sha256": "32d89c96219d5d923d4f10fe2f126983b7b9dcf2663bcca92c55669071db47d3",
    "sites": [
      {
        "line": 32,
        "column": 48,
        "method": "querySelector",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "command-palette-history-targets"
        ]
      },
      {
        "line": 33,
        "column": 49,
        "method": "querySelector",
        "argument": "sectionSelector",
        "classification": "source-classified",
        "controllers": [
          "command-palette-history-targets"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/ctr-client.ts",
    "sha256": "3b0ec4cc145e7a61231c6aa8858b63186d77323a6a3fc71e39c6b112592cb937",
    "sites": [
      {
        "line": 36,
        "column": 209,
        "method": "closest",
        "argument": "blocked",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/database-workspace-client.ts",
    "sha256": "0064fa36c98332b75edb786493d5ce6d1efbf7e923c7a0428c17a0a1a24df4b4",
    "sites": [
      {
        "line": 167,
        "column": 70,
        "method": "querySelector",
        "argument": "'[data-'+key+']'",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "database-workspace"
        ]
      },
      {
        "line": 216,
        "column": 114,
        "method": "querySelector",
        "argument": "'[name='+key+']'",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "database-workspace"
        ]
      },
      {
        "line": 218,
        "column": 143,
        "method": "querySelector",
        "argument": "selector",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "database-workspace"
        ]
      },
      {
        "line": 228,
        "column": 98,
        "method": "querySelector",
        "argument": "'[name='+key+']'",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "database-workspace"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/db-engines-client.ts",
    "sha256": "44ff318d01c6fec1e8b68a70b30161bdde38faa681dad2297cdc572c25c0436a",
    "sites": [
      {
        "line": 125,
        "column": 115,
        "method": "querySelector",
        "argument": "'[data-db-fact=\"' + key + '\"]'",
        "classification": "finite-nullable-page-presentation",
        "controllers": [
          "db-engines"
        ]
      },
      {
        "line": 223,
        "column": 62,
        "method": "querySelector",
        "argument": "selector",
        "classification": "finite-nullable-page-presentation",
        "controllers": [
          "db-engines"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/directory-privacy-client.ts",
    "sha256": "0c734dd73c16b10e99f050e93c26130db565f90ba9f8828ddd5dc323aaca2215",
    "sites": [
      {
        "line": 139,
        "column": 71,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/domain-workspace-client.ts",
    "sha256": "d57ca409939189a1099798dc07ca4e1bc9ca15d1428acc8caba54d5e151707c6",
    "sites": [
      {
        "line": 144,
        "column": 96,
        "method": "querySelector",
        "argument": "'[name=\"'+name+'\"]'",
        "classification": "source-classified",
        "controllers": [
          "domain-create-fields"
        ]
      },
      {
        "line": 146,
        "column": 71,
        "method": "querySelector",
        "argument": "'[data-domain-'+name+']'",
        "classification": "source-classified",
        "controllers": [
          "domain-workspace-buttons"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/email-disk-usage-client.ts",
    "sha256": "e1662815495bd63e09fa573261b7fea0f038604aae00c3897031cced89a0b12b",
    "sites": [
      {
        "line": 25,
        "column": 90,
        "method": "querySelector",
        "argument": "'[data-email-usage-' + key + ']'",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "email-disk-usage"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/file-share-links-client.ts",
    "sha256": "46e6ca912014c318a02111e3b1e2f653b6717546a6253ade35178d9849c4892a",
    "sites": [
      {
        "line": 28,
        "column": 90,
        "method": "querySelector",
        "argument": "'[data-file-share-' + key + ']'",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "file-share-links"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/file-workspace-client.ts",
    "sha256": "1abe9af5288bb6d0093021f9d9c0bac32d6e67e389dc815abee9e6222ec74897",
    "sites": [
      {
        "line": 176,
        "column": 56,
        "method": "querySelectorAll",
        "argument": "selector",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "file-workspace-browse-presentation",
          "file-workspace-trash-presentation"
        ]
      },
      {
        "line": 208,
        "column": 71,
        "method": "querySelector",
        "argument": "'[data-file-workspace-action=\"'+action+'\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "file-workspace-browse",
          "file-workspace-trash"
        ]
      },
      {
        "line": 224,
        "column": 77,
        "method": "querySelector",
        "argument": "'[data-file-workspace-action=\"'+action+'\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "file-workspace-browse",
          "file-workspace-trash"
        ]
      },
      {
        "line": 225,
        "column": 74,
        "method": "querySelector",
        "argument": "'[data-file-workspace-action=\"'+(browse?'chmod':'purge')+'\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "file-workspace-browse",
          "file-workspace-trash"
        ]
      },
      {
        "line": 297,
        "column": 93,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 310,
        "column": 239,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 356,
        "column": 241,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 440,
        "column": 183,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 461,
        "column": 92,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 473,
        "column": 264,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/home-tools-client.ts",
    "sha256": "e74416a05e09aaa336187f2e398f3e41af6fc0701c8f2d305945478170be8857",
    "sites": [
      {
        "line": 21,
        "column": 80,
        "method": "querySelectorAll",
        "argument": "selector",
        "classification": "finite-unique-owned-controls",
        "controllers": [
          "panel-home-tools"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/login-client.ts",
    "sha256": "a3d180db3d50054ae87a8efa23887c35ef3afe4a94302ced2c05f01a8301eda4",
    "sites": [
      {
        "line": 40,
        "column": 58,
        "method": "querySelector",
        "argument": "'[name=\"' + name + '\"]'",
        "classification": "source-classified",
        "controllers": [
          "login-credentials",
          "login-enrollment",
          "login-password-change",
          "login-setup"
        ]
      },
      {
        "line": 42,
        "column": 72,
        "method": "querySelector",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "login-view-switches"
        ]
      },
      {
        "line": 320,
        "column": 43,
        "method": "getElementById",
        "argument": "button.getAttribute('data-target')",
        "classification": "source-classified",
        "controllers": [
          "login-password-toggle-target"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/mail-attachments-client.ts",
    "sha256": "28555c98362f574e39d5971f9516b94598b1cb8727fc15849ebd1a0f35bcad1b",
    "sites": []
  },
  {
    "path": "apps/web/src/mail-calendar-client.ts",
    "sha256": "00c7e2ac9b5eb22fa0bee79db469ee345b46f664f5aa4bd4d1feeb65836d8b4f",
    "sites": [
      {
        "line": 28,
        "column": 91,
        "method": "querySelector",
        "argument": "'[data-calendar-' + key + ']'",
        "classification": "source-classified",
        "controllers": [
          "mail-calendar-controls"
        ]
      },
      {
        "line": 29,
        "column": 94,
        "method": "querySelector",
        "argument": "'[data-calendar-' + key + ']'",
        "classification": "source-classified",
        "controllers": [
          "mail-calendar-controls"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/mail-calendar-view-client.ts",
    "sha256": "c9e12b9be9d11e9fc19c172f45a0683b887178a28d0acb52b982499b227750ae",
    "sites": [
      {
        "line": 178,
        "column": 135,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 179,
        "column": 97,
        "method": "querySelector",
        "argument": "'[data-calview-' + key + ']'",
        "classification": "source-classified",
        "controllers": [
          "mail-calendar-view-controls"
        ]
      },
      {
        "line": 180,
        "column": 150,
        "method": "querySelector",
        "argument": "'[data-calview-field=\"' + key + '\"]'",
        "classification": "source-classified",
        "controllers": [
          "mail-calendar-view-controls"
        ]
      },
      {
        "line": 337,
        "column": 39,
        "method": "querySelector",
        "argument": "'[data-calview-day=\"' + calendarDayString(day) + '\"]'",
        "classification": "source-classified",
        "controllers": [
          "mail-calendar-day-focus"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/mail-compose-editor-client.ts",
    "sha256": "b1b17c9dcaf0b54998d6f0136946845dde55bd5e76a54d671c9a2617e5604558",
    "sites": [
      {
        "line": 21,
        "column": 34,
        "method": "querySelector",
        "argument": "'[data-mail-recip=\"' + field + '\"]'",
        "classification": "finite-recipient-kind-controls",
        "controllers": [
          "mail-compose-recipient-controls"
        ]
      },
      {
        "line": 29,
        "column": 35,
        "method": "querySelector",
        "argument": "'[data-mail-recip=\"' + field + '\"] ul'",
        "classification": "finite-recipient-kind-controls",
        "controllers": [
          "mail-compose-recipient-controls"
        ]
      },
      {
        "line": 30,
        "column": 36,
        "method": "querySelector",
        "argument": "'[data-mail-recip-input=\"' + field + '\"]'",
        "classification": "finite-recipient-kind-controls",
        "controllers": [
          "mail-compose-recipient-controls"
        ]
      },
      {
        "line": 245,
        "column": 43,
        "method": "querySelectorAll",
        "argument": "'[data-mail-chip=\"' + field + '\"]'",
        "classification": "runtime-recipient-chip-collection",
        "controllers": [
          "mail-compose-recipient-controls"
        ]
      },
      {
        "line": 268,
        "column": 41,
        "method": "querySelectorAll",
        "argument": "'[data-mail-chip=\"' + field + '\"]'",
        "classification": "runtime-recipient-chip-collection",
        "controllers": [
          "mail-compose-recipient-controls"
        ]
      },
      {
        "line": 269,
        "column": 38,
        "method": "querySelector",
        "argument": "'#compose-' + field",
        "classification": "finite-recipient-kind-controls",
        "controllers": [
          "mail-compose-recipient-controls"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/mail-compose-identities-client.ts",
    "sha256": "238d29fe962998664f38325dae0bf2649c8431cedb1ea4c042afad7245fa88a7",
    "sites": []
  },
  {
    "path": "apps/web/src/mail-connect-devices-client.ts",
    "sha256": "e904b6f29a9911c17ae4cdeb8d97f1d28afb83080d88c10bb0e3a677fdd7459d",
    "sites": []
  },
  {
    "path": "apps/web/src/mail-contact-groups-client.ts",
    "sha256": "f4b6c149242cdfb9db886bfded93f891d1f9f2650a31400a4a195ee43ffdcb1f",
    "sites": [
      {
        "line": 36,
        "column": 86,
        "method": "querySelector",
        "argument": "'[data-groups-' + key + ']'",
        "classification": "source-classified",
        "controllers": [
          "mail-contact-groups-controls"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/mail-contacts-tools-client.ts",
    "sha256": "283bb53e8983e441029a59c97a89486d3f80af0e46911ee2ecd1d3b23bd712a4",
    "sites": [
      {
        "line": 103,
        "column": 85,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/mail-contacts-workspace-client.ts",
    "sha256": "beee3b625040c9c9232127c69d80e454fc0f3f135c83dca8a99cd4c8c8d23381",
    "sites": [
      {
        "line": 94,
        "column": 135,
        "method": "querySelector",
        "argument": "'[data-contact-'+key+']'",
        "classification": "source-classified",
        "controllers": [
          "mail-contacts-buttons"
        ]
      },
      {
        "line": 103,
        "column": 135,
        "method": "querySelector",
        "argument": "'[name='+key+']'",
        "classification": "source-classified",
        "controllers": [
          "mail-contacts-fields"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/mail-disk-usage-client.ts",
    "sha256": "69fe4bda62fd9251ce4100ab8d17fbc8cc3df5e6e0bd2696d3c68cac93add538",
    "sites": [
      {
        "line": 102,
        "column": 103,
        "method": "querySelector",
        "argument": "'[data-mail-usage-fact=\"' + key + '\"]'",
        "classification": "source-classified",
        "controllers": [
          "mail-usage-facts"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/mail-draft-client.ts",
    "sha256": "12935f157150786dc5c474cc2703609605c2d818616763a6121d841642471050",
    "sites": [
      {
        "line": 23,
        "column": 118,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/mail-folder-workspace-client.ts",
    "sha256": "27a16f9f2dc9a9a4c8c1f620304846fc1400a7060189c74df25dd75b0a7ad726",
    "sites": [
      {
        "line": 269,
        "column": 877,
        "method": "querySelector",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "mail-folder-template-projections"
        ]
      },
      {
        "line": 277,
        "column": 109,
        "method": "querySelector",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "mail-folder-template-projections"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/mail-folders-client.ts",
    "sha256": "7afc1dbe8d7fe906fedd850553be89f1f7f943e97db56975677afe8eb3c056cc",
    "sites": [
      {
        "line": 69,
        "column": 103,
        "method": "querySelector",
        "argument": "'[data-mail-folders-fact=\"' + key + '\"]'",
        "classification": "source-classified",
        "controllers": [
          "mail-folder-facts"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/mail-identities-client.ts",
    "sha256": "a8ca60e268f46535f49646c9af862ab62e018abb00d22682e15afce09118b7a3",
    "sites": []
  },
  {
    "path": "apps/web/src/mail-mailbox-forwarders-client.ts",
    "sha256": "3252069cac6873c5b09e4484eb79eb7a7f82ea66d3062d6fc10cb177a1353dee",
    "sites": []
  },
  {
    "path": "apps/web/src/mail-mailbox-preferences-client.ts",
    "sha256": "833fb35ee52608c482984127322a94c36e69c61ad40ea720a4c0a022d205c13a",
    "sites": [
      {
        "line": 65,
        "column": 77,
        "method": "querySelector",
        "argument": "`select[name=\"${name}\"]`",
        "classification": "source-classified",
        "controllers": [
          "mail-preferences-selects"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/mail-search-client.ts",
    "sha256": "e592cf24bbaae99112375d5300b5b928506a6d11dbec69e8fb8ac4f0a6eb08a8",
    "sites": [
      {
        "line": 70,
        "column": 88,
        "method": "querySelector",
        "argument": "'[data-mail-search-' + key + ']'",
        "classification": "source-classified",
        "controllers": [
          "mail-search-detail-fields"
        ]
      },
      {
        "line": 76,
        "column": 167,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/mail-send-client.ts",
    "sha256": "a3960c0a03e3c97cd73ca67b26ae136f63af2968c8cf4ccacbd1625504e6196d",
    "sites": [
      {
        "line": 19,
        "column": 66,
        "method": "querySelectorAll",
        "argument": "`[data-mail-chip=\"${kind}\"]`",
        "classification": "source-classified",
        "controllers": [
          "compose-recipient-chips"
        ]
      },
      {
        "line": 20,
        "column": 39,
        "method": "getElementById",
        "argument": "`compose-${kind}`",
        "classification": "source-classified",
        "controllers": [
          "compose-recipient-input-ids"
        ]
      },
      {
        "line": 104,
        "column": 49,
        "method": "getElementById",
        "argument": "id",
        "classification": "source-classified",
        "controllers": [
          "compose-clear-accepted-input-ids"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/mail-spam-client.ts",
    "sha256": "400b811eb4493528a1a77d6c16cc1284da4b3dac0cd7e653bb3acb235b4d3af0",
    "sites": [
      {
        "line": 42,
        "column": 112,
        "method": "querySelector",
        "argument": "'[name=\"' + name + '\"]'",
        "classification": "source-classified",
        "controllers": [
          "mail-spam-fields"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/mail-track-delivery-client.ts",
    "sha256": "67708130bc720b2225b674ff3c3364a28896f4868816fae46c5ac1ccb93abe89",
    "sites": [
      {
        "line": 71,
        "column": 103,
        "method": "querySelector",
        "argument": "'[data-mail-track-fact=\"' + key + '\"]'",
        "classification": "source-classified",
        "controllers": [
          "mail-track-facts"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/mail-vacation-workspace-client.ts",
    "sha256": "3e3f0e2358f89c98aded9aa6555be3231a4d4deccfccc459e73f0cc2c0295cd1",
    "sites": [
      {
        "line": 85,
        "column": 178,
        "method": "querySelector",
        "argument": "'[data-vacation-'+key+']'",
        "classification": "source-classified",
        "controllers": [
          "mail-vacation-buttons"
        ]
      },
      {
        "line": 93,
        "column": 176,
        "method": "querySelector",
        "argument": "'[name='+key+']'",
        "classification": "source-classified",
        "controllers": [
          "mail-vacation-fields"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/mailx-archive-client.ts",
    "sha256": "166a0aa9cf7fc14385c9bd27916f0e669846f6b29146e4302a9110b0b3054138",
    "sites": [
      {
        "line": 57,
        "column": 113,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 60,
        "column": 103,
        "method": "querySelector",
        "argument": "'[data-mailx-archive-fact=\"' + key + '\"]'",
        "classification": "source-classified",
        "controllers": [
          "mailx-archive-facts"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/mailx-collections-client.ts",
    "sha256": "652a340f90490b9ce85e562728b2424ceb2182fd2b075e8130d46a98ba04394e",
    "sites": [
      {
        "line": 53,
        "column": 82,
        "method": "querySelector",
        "argument": "'[data-mailx-' + key + ']'",
        "classification": "source-classified",
        "controllers": [
          "mailx-collections-controls"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/mailx-mail-tools-client.ts",
    "sha256": "0b63ff40ca74ac2d9103cc7ff3a7c632000dd0a55e4ad6daa66f4f57c2033e28",
    "sites": [
      {
        "line": 89,
        "column": 113,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 91,
        "column": 103,
        "method": "querySelector",
        "argument": "'[data-mailx-tools-fact=\"' + key + '\"]'",
        "classification": "source-classified",
        "controllers": [
          "mailx-list-delivery-facts"
        ]
      },
      {
        "line": 145,
        "column": 113,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 147,
        "column": 103,
        "method": "querySelector",
        "argument": "'[data-mailx-tools-fact=\"' + key + '\"]'",
        "classification": "source-classified",
        "controllers": [
          "mailx-spam-delivery-facts"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/mailx-whm-client.ts",
    "sha256": "59f7a9765a047f244a7c060343bca89d51ef9d7f1917be375cb9a7f17da65ce1",
    "sites": [
      {
        "line": 72,
        "column": 105,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 73,
        "column": 102,
        "method": "querySelector",
        "argument": "'[data-mailx-field=\"' + key + '\"]'",
        "classification": "source-classified",
        "controllers": [
          "mailx-whm-bcc-fields",
          "mailx-whm-marketing-fields",
          "mailx-whm-relay-fields",
          "mailx-whm-spam-fields"
        ]
      },
      {
        "line": 81,
        "column": 112,
        "method": "querySelector",
        "argument": "'[data-mailx-fact=\"' + key + '\"]'",
        "classification": "source-classified",
        "controllers": [
          "mailx-whm-common-facts",
          "mailx-whm-spam-facts"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/mobile-navigation-client.ts",
    "sha256": "d1bf031492d1b33e57c0b7b26f94db0b92b2188a055cd83eb3858d8e788ebd03",
    "sites": [
      {
        "line": 24,
        "column": 65,
        "method": "querySelectorAll",
        "argument": "focusableSelector",
        "classification": "source-classified",
        "controllers": [
          "overlay-focus-policy"
        ]
      },
      {
        "line": 55,
        "column": 36,
        "method": "matches",
        "argument": "focusableSelector",
        "classification": "source-classified",
        "controllers": [
          "shared-focus-selector-match"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/ops-file-sharing-client.ts",
    "sha256": "524303415364d89679d5c9ff9e34ffe3838468aea4ba7bea100b1d2920cc975e",
    "sites": [
      {
        "line": 53,
        "column": 101,
        "method": "querySelector",
        "argument": "'[data-ops-shares-action=\"' + key + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "ops-file-sharing-dynamic-48"
        ]
      },
      {
        "line": 59,
        "column": 110,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 72,
        "column": 105,
        "method": "querySelector",
        "argument": "'[data-ops-shares-fact=\"' + key + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "ops-file-sharing-dynamic-57"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/ops-integrations-client.ts",
    "sha256": "f0c69e1a4f0af6cbd1d9938a6b6264f7907a073fcaaa714f78c1f33a582d7c75",
    "sites": [
      {
        "line": 53,
        "column": 101,
        "method": "querySelector",
        "argument": "'[data-ops-int-action=\"' + key + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "ops-integrations-dynamic-48"
        ]
      },
      {
        "line": 58,
        "column": 107,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 75,
        "column": 105,
        "method": "querySelector",
        "argument": "'[data-ops-int-fact=\"' + key + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "ops-integrations-dynamic-56"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/ops-nodes-client.ts",
    "sha256": "6afa2a3e522e756deee7c0123771648a69e37a3d0c23849990d47b89fc7455db",
    "sites": [
      {
        "line": 52,
        "column": 101,
        "method": "querySelector",
        "argument": "'[data-ops-nodes-' + name + ']'",
        "classification": "finite-source-classified",
        "controllers": [
          "ops-nodes-dynamic-36"
        ]
      },
      {
        "line": 53,
        "column": 101,
        "method": "querySelector",
        "argument": "'[data-ops-nodes-action=\"' + key + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "ops-nodes-dynamic-37"
        ]
      },
      {
        "line": 59,
        "column": 109,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 72,
        "column": 105,
        "method": "querySelector",
        "argument": "'[data-ops-nodes-fact=\"' + key + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "ops-nodes-dynamic-47"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/ops-terminal-client.ts",
    "sha256": "a4d846656a95fe4b2331bb463dbea9a4d891fc050be922ea25e0129bf8d59248",
    "sites": [
      {
        "line": 50,
        "column": 102,
        "method": "querySelector",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "ops-terminal-forwarded"
        ]
      },
      {
        "line": 62,
        "column": 183,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/panel-handoff-client.ts",
    "sha256": "34db7c577101c7e274cb83388a28a159399bad3fca96406d27ea43cc00c6cd39",
    "sites": [
      {
        "line": 70,
        "column": 49,
        "method": "getElementById",
        "argument": "id",
        "classification": "source-classified",
        "controllers": [
          "handoff-mailbox-select-id"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/panel-tools-client.ts",
    "sha256": "7cd3246b235f2110e0151f5e6865bdca49907d02ec7c75d516a9e2a7802b86ab",
    "sites": [
      {
        "line": 16,
        "column": 114,
        "method": "querySelector",
        "argument": "selector",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "panel-api-shell",
          "account-packages",
          "panel-backups",
          "panel-config-code",
          "panel-error-reporting",
          "panel-metrics-export",
          "panel-plugin-import",
          "panel-projects",
          "panel-python-runtimes"
        ]
      },
      {
        "line": 30,
        "column": 85,
        "method": "closest",
        "argument": "blocked",
        "classification": "ancestor-eligibility-policy",
        "controllers": [
          "panel-api-shell",
          "account-packages",
          "panel-backups",
          "panel-config-code",
          "panel-error-reporting",
          "panel-metrics-export",
          "panel-plugin-import",
          "panel-projects",
          "panel-python-runtimes"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/password-generate-client.ts",
    "sha256": "ba6972400e5b602cf936624e7fc7db2a3affebc18fd5cf9ba53fef1b2fd95095",
    "sites": [
      {
        "line": 37,
        "column": 78,
        "method": "getElementById",
        "argument": "button.dataset.passwordTarget",
        "classification": "source-classified",
        "controllers": [
          "account-password-reveal-target"
        ]
      },
      {
        "line": 38,
        "column": 54,
        "method": "closest",
        "argument": "unavailable",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 38,
        "column": 319,
        "method": "closest",
        "argument": "unavailable",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 53,
        "column": 52,
        "method": "closest",
        "argument": "accountCreation ? 'form[data-create-account-form]' : 'form[data-mailbox-form]'",
        "classification": "finite-owning-form-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 54,
        "column": 54,
        "method": "closest",
        "argument": "unavailable",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 56,
        "column": 57,
        "method": "getElementById",
        "argument": "targetId",
        "classification": "source-classified",
        "controllers": [
          "generated-password-target"
        ]
      },
      {
        "line": 57,
        "column": 218,
        "method": "closest",
        "argument": "unavailable",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 58,
        "column": 54,
        "method": "querySelector",
        "argument": "accountCreation ? '[data-account-create-status]' : '[data-mailbox-status]'",
        "classification": "source-classified",
        "controllers": [
          "password-generator-status-projections"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/plan-editor.ts",
    "sha256": "8e7c378c3bce8a9e97f3d5fee3640ad2fb0a373cae87ab7ead420d035bdf469f",
    "sites": [
      {
        "line": 143,
        "column": 148,
        "method": "querySelectorAll",
        "argument": "'[data-plan-review-' + slot + ']'",
        "classification": "finite-plan-review-cell-selector",
        "controllers": [
          "native-plan-review"
        ]
      },
      {
        "line": 174,
        "column": 57,
        "method": "querySelector",
        "argument": "'[data-plan-review-' + slot + ']'",
        "classification": "finite-plan-review-cell-selector",
        "controllers": [
          "native-plan-review"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/presentation-tabs-client.ts",
    "sha256": "f961db74e77f3543c1f57968290656fe65f19cafc98fae6c2c407530b1256a33",
    "sites": [
      {
        "line": 15,
        "column": 57,
        "method": "querySelectorAll",
        "argument": "rootSelector",
        "classification": "literal-workspace-root-reference",
        "controllers": [
          "presentation-tabs"
        ]
      },
      {
        "line": 17,
        "column": 93,
        "method": "querySelectorAll",
        "argument": "selector",
        "classification": "finite-owned-control-selector",
        "controllers": [
          "presentation-tabs"
        ]
      },
      {
        "line": 17,
        "column": 132,
        "method": "closest",
        "argument": "rootSelector",
        "classification": "literal-owning-workspace-root-reference",
        "controllers": [
          "presentation-tabs"
        ]
      },
      {
        "line": 51,
        "column": 118,
        "method": "closest",
        "argument": "rootSelector",
        "classification": "literal-owning-workspace-root-reference",
        "controllers": [
          "presentation-tabs"
        ]
      },
      {
        "line": 61,
        "column": 127,
        "method": "closest",
        "argument": "rootSelector",
        "classification": "literal-owning-workspace-root-reference",
        "controllers": [
          "presentation-tabs"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/prompt-client.ts",
    "sha256": "4bcc3eadb01c90a92dcedac44cc2851aa63259aceac774af21916c2b644d0f2c",
    "sites": [
      {
        "line": 59,
        "column": 84,
        "method": "getElementById",
        "argument": "id",
        "classification": "cloned-prompt-descendant-identity-guard",
        "controllers": [
          "shared-prompt-dialog"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/sec-security-client.ts",
    "sha256": "82d3a2e25f10988eb314ba47c3c2cbdff56700a275cb8632b0bc1180500f86f1",
    "sites": [
      {
        "line": 49,
        "column": 100,
        "method": "querySelector",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "sec-kit-account-cloudflare",
          "sec-kit-account-waf",
          "dns-cluster-members",
          "sec-kit-compiler-access",
          "sec-kit-dns-cluster",
          "sec-kit-dns-providers",
          "sec-kit-flood",
          "sec-kit-panel-access",
          "sec-kit-waf",
          "whm-db-profiles"
        ]
      },
      {
        "line": 50,
        "column": 104,
        "method": "querySelectorAll",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "sec-kit-account-cloudflare",
          "sec-kit-account-waf",
          "dns-cluster-members",
          "sec-kit-compiler-access",
          "sec-kit-dns-cluster",
          "sec-kit-dns-providers",
          "sec-kit-flood",
          "sec-kit-panel-access",
          "sec-kit-waf",
          "whm-db-profiles"
        ]
      },
      {
        "line": 57,
        "column": 65,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 133,
        "column": 156,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/service-users-client.ts",
    "sha256": "565f787c65c614419f496ab8308f1b63ecf94297e6788e6e395e47f242ffdd11",
    "sites": [
      {
        "line": 25,
        "column": 90,
        "method": "querySelector",
        "argument": "'[data-service-user-' + key + ']'",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "service-users"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/site-health-client.ts",
    "sha256": "6750958048f2087013e35191db35e3dff692d9ecfa3d5929bb48862d389e6e84",
    "sites": [
      {
        "line": 56,
        "column": 83,
        "method": "querySelector",
        "argument": "'[data-health-' + key + ']'",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "site-health"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/sw-addon-services-client.ts",
    "sha256": "277b5c3af7e1fe61d02979378d75b8ef36141aaeaa09647fd2a85592cd073b42",
    "sites": [
      {
        "line": 38,
        "column": 67,
        "method": "closest",
        "argument": "blocked",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/sw-app-projects-client.ts",
    "sha256": "18f7a4e35491191fdc0d491729ada9e5234a702851e0134f381929a47eb83c53",
    "sites": []
  },
  {
    "path": "apps/web/src/sw-applications-client.ts",
    "sha256": "3f760aa3f1896d942d9b2572b72cf62c7ea636731bab39a293d5f7ea69628336",
    "sites": [
      {
        "line": 18,
        "column": 92,
        "method": "querySelector",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "sw-applications-forwarded"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/sw-containers-client.ts",
    "sha256": "d572b07e96cb8ab042d11adc6100b9bb5d0d3d45f659533059b60faf236af6da",
    "sites": [
      {
        "line": 50,
        "column": 67,
        "method": "closest",
        "argument": "blocked",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 116,
        "column": 145,
        "method": "querySelector",
        "argument": "'tbody[data-sw-' + key + ']'",
        "classification": "finite-source-classified",
        "controllers": [
          "sw-containers-dynamic-114"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/sw-deployments-client.ts",
    "sha256": "48a5b210f7864ab4ba7614fd3e33375a80e84866f0fa3c84f39c5b4127ecbc52",
    "sites": [
      {
        "line": 47,
        "column": 87,
        "method": "querySelector",
        "argument": "'[data-sw-dep-' + key + ']'",
        "classification": "finite-source-classified",
        "controllers": [
          "sw-deployments-dynamic-43"
        ]
      },
      {
        "line": 55,
        "column": 100,
        "method": "closest",
        "argument": "blocked",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/sw-optimize-client.ts",
    "sha256": "32f829eff0957a189e07cef751b6490c1f8c028579ea4560dfda6a5f1d45b6ae",
    "sites": [
      {
        "line": 23,
        "column": 118,
        "method": "querySelector",
        "argument": "'[data-sw-optimize-' + key + ']'",
        "classification": "finite-source-classified",
        "controllers": [
          "sw-optimize-dynamic-18"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/ui-theme-client.ts",
    "sha256": "4ca2c4c6b8a8e0a66dacf4d70bba23f4e4b64007a8a3fdda6ac3b6bb31a432e8",
    "sites": [
      {
        "line": 41,
        "column": 46,
        "method": "querySelectorAll",
        "argument": "selector",
        "classification": "finite-unique-required-controls",
        "controllers": [
          "ui-theme-preferences"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-account-admin-client.ts",
    "sha256": "0e69e838d04bc92ad55722db401435c8c870b58d3788286b8f7839e0c30bb02a",
    "sites": [
      {
        "line": 65,
        "column": 86,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-account-health-client.ts",
    "sha256": "25b42232f6118bc0f349a8b3817e06295159e6af5cf6926550f47833c413173e",
    "sites": [
      {
        "line": 76,
        "column": 91,
        "method": "querySelector",
        "argument": "'[data-whm-health-' + name + ']'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-account-health-dynamic-71"
        ]
      },
      {
        "line": 233,
        "column": 115,
        "method": "querySelector",
        "argument": "'[data-whm-health-account=\"' + account.username + '\"]'",
        "classification": "runtime-generated-optional",
        "controllers": [
          "whm-account-health-dynamic-224"
        ]
      },
      {
        "line": 275,
        "column": 137,
        "method": "querySelector",
        "argument": "'[data-whm-health-account=\"' + name + '\"]'",
        "classification": "runtime-generated-optional",
        "controllers": [
          "whm-account-health-dynamic-266"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-account-repair-client.ts",
    "sha256": "19347e0e075e39a2d8085ec99580e8e5d49f5a8374b92108dd6085f0cb1bebd2",
    "sites": [
      {
        "line": 18,
        "column": 90,
        "method": "querySelector",
        "argument": "'[data-account-repair-' + key + ']'",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "whm-account-repair"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-announcements-client.ts",
    "sha256": "f71dbe26a35bf6895d0216c3baa884781b8a9269b90979b0c94c6198b0e1abd2",
    "sites": [
      {
        "line": 70,
        "column": 90,
        "method": "querySelector",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "whm-announcements-forwarded"
        ]
      },
      {
        "line": 82,
        "column": 128,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-backup-destinations-client.ts",
    "sha256": "a4fe17b9c803d4d2222fafe45e10e8dcbc80a31fec57230cf69a7e127db7ab79",
    "sites": [
      {
        "line": 92,
        "column": 118,
        "method": "querySelector",
        "argument": "'[data-destination-field=\"'+name+'\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-backup-destinations-dynamic-43"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-backup-files-client.ts",
    "sha256": "ea7e1d1078de23180ac30c4109eaa32bb67aa7f97a4970b95572fe802aa2410f",
    "sites": [
      {
        "line": 88,
        "column": 91,
        "method": "querySelector",
        "argument": "'[data-backup-files-' + name + ']'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-backup-files-dynamic-80"
        ]
      },
      {
        "line": 103,
        "column": 30,
        "method": "matches",
        "argument": "selector",
        "classification": "finite-exact-template-slot",
        "controllers": [
          "whm-backup-files-dynamic-80"
        ]
      },
      {
        "line": 103,
        "column": 79,
        "method": "querySelectorAll",
        "argument": "selector",
        "classification": "finite-exact-template-slot",
        "controllers": [
          "whm-backup-files-dynamic-80"
        ]
      },
      {
        "line": 125,
        "column": 87,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-backups-client.ts",
    "sha256": "da62979a0fea02babc8e5e02cf30f02c1a906735cc3d7226d0793a8c8ab13779",
    "sites": [
      {
        "line": 178,
        "column": 91,
        "method": "querySelector",
        "argument": "'#backup-layout-' + key",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-backups-dynamic-104"
        ]
      },
      {
        "line": 179,
        "column": 94,
        "method": "querySelector",
        "argument": "'#backup-layout-' + key",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-backups-dynamic-105"
        ]
      },
      {
        "line": 180,
        "column": 94,
        "method": "querySelector",
        "argument": "'[data-backup-action=\"' + key + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-backups-dynamic-106"
        ]
      },
      {
        "line": 826,
        "column": 90,
        "method": "querySelector",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "whm-backups-forwarded"
        ]
      },
      {
        "line": 827,
        "column": 104,
        "method": "querySelectorAll",
        "argument": "'[data-backup-action=\"' + key + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-backups-dynamic-371"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-composer-client.ts",
    "sha256": "4c4d9a1ba2cb11743e732585d5daca64dc6fad6d4ef1ded9665e6da33c4196c2",
    "sites": [
      {
        "line": 36,
        "column": 118,
        "method": "querySelector",
        "argument": "'[data-composer-' + key + ']'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-composer-dynamic-29"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-configuration-health-client.ts",
    "sha256": "3ce99af59f931d1bdc8bd91e8c14bedac7d63f728cbdda20a08caf9ffa011761",
    "sites": [
      {
        "line": 17,
        "column": 78,
        "method": "querySelector",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "whm-configuration-health-forwarded"
        ]
      },
      {
        "line": 25,
        "column": 134,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 47,
        "column": 57,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-database-tuning-client.ts",
    "sha256": "608b2fd2033dbe6cf75fb4dc9d3ffd2fa5134c824e80df0ec2c2e196c4b19f73",
    "sites": [
      {
        "line": 95,
        "column": 137,
        "method": "querySelector",
        "argument": "'[data-db-tuning-fact=\"' + name + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-database-tuning-dynamic-87"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-databases-client.ts",
    "sha256": "2db7791e5a4fda10f10a28e47b46a2020721a1508116a5c0e0a454c6a466ac86",
    "sites": [
      {
        "line": 148,
        "column": 65,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 150,
        "column": 67,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 165,
        "column": 54,
        "method": "querySelector",
        "argument": "'[data-whm-db-fact=\"' + key + '\"]'",
        "classification": "finite-conditional-required",
        "controllers": [
          "whm-databases-dynamic-136"
        ]
      },
      {
        "line": 172,
        "column": 81,
        "method": "querySelector",
        "argument": "'[data-whm-db-rows=\"'+name+'\"]'",
        "classification": "finite-conditional-required",
        "controllers": [
          "whm-databases-dynamic-143"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-developer-client.ts",
    "sha256": "7cfa2510149a1b014fbd0634897d3f203e2f5a971e2500f5158f38d23c9547c4",
    "sites": [
      {
        "line": 58,
        "column": 95,
        "method": "querySelector",
        "argument": "s",
        "classification": "source-classified",
        "controllers": [
          "whm-developer-forwarded"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-dns-client.ts",
    "sha256": "abe150a0fb15f7b5b4f11d59455d5428ab18a4797ec85c61bac6fea23a1be749",
    "sites": [
      {
        "line": 27,
        "column": 94,
        "method": "querySelector",
        "argument": "'[data-dns-' + key + ']'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-dns-dynamic-23"
        ]
      },
      {
        "line": 34,
        "column": 71,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-dns-tools-client.ts",
    "sha256": "1f5a5d1caa72fbb054f7dbd7240018bf77d1def88891530152e2e93c0c70fbf1",
    "sites": [
      {
        "line": 140,
        "column": 102,
        "method": "querySelector",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "whm-dns-tools-forwarded"
        ]
      },
      {
        "line": 148,
        "column": 112,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 190,
        "column": 106,
        "method": "querySelectorAll",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "whm-dns-tools-forwarded"
        ]
      },
      {
        "line": 197,
        "column": 50,
        "method": "querySelectorAll",
        "argument": "'[data-whm-dns-tools-page=\"' + key + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-dns-tools-dynamic-166"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-domains-client.ts",
    "sha256": "5649816f1f5a908fe2669f29a50d1203ff834f179bb4cae8b9585f7086132f1a",
    "sites": [
      {
        "line": 54,
        "column": 95,
        "method": "querySelector",
        "argument": "'[data-whm-domain-' + name + ']'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-domains-dynamic-54"
        ]
      },
      {
        "line": 55,
        "column": 138,
        "method": "querySelector",
        "argument": "'[name=\"' + name + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-domains-dynamic-55"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-firewall-client.ts",
    "sha256": "038905da85d2cec72b11bb9cbef35fc60117c46f66bdae35a4d07e5e852f8ea0",
    "sites": [
      {
        "line": 241,
        "column": 60,
        "method": "querySelector",
        "argument": "'[data-whm-firewall-panel=\"' + kind + '\"] table'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-firewall-dynamic-117"
        ]
      },
      {
        "line": 395,
        "column": 150,
        "method": "querySelector",
        "argument": "'[name=\"' + name + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-firewall-dynamic-164"
        ]
      },
      {
        "line": 403,
        "column": 68,
        "method": "querySelector",
        "argument": "'[data-firewall-action=\"' + hookName + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-firewall-dynamic-172"
        ]
      },
      {
        "line": 406,
        "column": 206,
        "method": "querySelector",
        "argument": "'[name=\"' + name + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-firewall-dynamic-175"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-ftp-log-client.ts",
    "sha256": "7f6e2ea7e93dd6590516b3fdb0ec20b7d97140c32b8f1c25c6713817941878d9",
    "sites": [
      {
        "line": 123,
        "column": 103,
        "method": "querySelector",
        "argument": "'[data-ftp-log-fact=\"' + key + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-ftp-log-dynamic-115"
        ]
      },
      {
        "line": 142,
        "column": 64,
        "method": "querySelectorAll",
        "argument": "selector",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "whm-ftp-log-workspace-controls"
        ]
      },
      {
        "line": 162,
        "column": 52,
        "method": "querySelector",
        "argument": "'[data-ftp-log-table=\"' + key + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-ftp-log-dynamic-137"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-ips-client.ts",
    "sha256": "ec0729de6e4f63e6fe71b316aa177fcb087ccdfdea2d78c73eb20737815e6abc",
    "sites": [
      {
        "line": 63,
        "column": 109,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-jobs-client.ts",
    "sha256": "ac5e6a22202f06a60f74650a34b9c0ad75345d389f42fba30d59df3564d84520",
    "sites": [
      {
        "line": 83,
        "column": 90,
        "method": "querySelector",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "whm-jobs-forwarded"
        ]
      },
      {
        "line": 125,
        "column": 108,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 157,
        "column": 115,
        "method": "querySelector",
        "argument": "'[data-whm-jobs-field=\"' + key + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-jobs-dynamic-119"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-languages-client.ts",
    "sha256": "f88008663d0e43b37c7f73cd732d04609248cb78e1848b98a7589c3760675884",
    "sites": [
      {
        "line": 46,
        "column": 90,
        "method": "querySelector",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "whm-languages-forwarded"
        ]
      },
      {
        "line": 47,
        "column": 92,
        "method": "querySelectorAll",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "whm-languages-forwarded"
        ]
      },
      {
        "line": 55,
        "column": 144,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-log-tools-client.ts",
    "sha256": "5af645800a3aba9b8a015ff291905e0f3a0fa17c4ce29abf4fd0da5980a540c3",
    "sites": [
      {
        "line": 46,
        "column": 94,
        "method": "querySelector",
        "argument": "selector",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "whm-log-tools"
        ]
      },
      {
        "line": 63,
        "column": 104,
        "method": "querySelector",
        "argument": "`[data-log-tools-fact=\"${name}\"]`",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "whm-log-tools"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-mail-log-client.ts",
    "sha256": "916b913f7703e4418fe7b23983b068a5ea6230fc21eeef81b4611a3df7d84f1b",
    "sites": [
      {
        "line": 143,
        "column": 103,
        "method": "querySelector",
        "argument": "'[data-mail-log-fact=\"' + key + '\"]'",
        "classification": "finite-conditional-required",
        "controllers": [
          "whm-mail-log-dynamic-118"
        ]
      },
      {
        "line": 217,
        "column": 54,
        "method": "querySelector",
        "argument": "'[data-mail-monitor-table=\"' + key + '\"]'",
        "classification": "finite-conditional-required",
        "controllers": [
          "whm-mail-log-dynamic-192"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-mail-quality-client.ts",
    "sha256": "3be9838f887e8a08e50f99007527cd40e64b1952fae34dea36d69dd40dc0d074",
    "sites": [
      {
        "line": 134,
        "column": 103,
        "method": "querySelector",
        "argument": "'[data-whm-mail-quality-fact=\"' + key + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-mail-quality-dynamic-109"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-mail-queue-client.ts",
    "sha256": "e5e5f9b36239d17cc0d35c0ab7b6adcf5e99ae82f151887b954db1d5d890ed81",
    "sites": [
      {
        "line": 66,
        "column": 95,
        "method": "querySelector",
        "argument": "'[data-whm-mail-queue-filter=\"' + name + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-mail-queue-dynamic-58"
        ]
      },
      {
        "line": 95,
        "column": 113,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 124,
        "column": 93,
        "method": "querySelector",
        "argument": "'[data-whm-mail-queue-count=\"' + name + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-mail-queue-dynamic-92"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-mail-server-client.ts",
    "sha256": "cf66e4b65ef8421650a8c6ced0ead369183ed7c00ea8649e75bf514594c8a4ca",
    "sites": [
      {
        "line": 127,
        "column": 110,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 132,
        "column": 88,
        "method": "querySelector",
        "argument": "'[data-whm-mail-server-' + name + ']'",
        "classification": "finite-conditional-required",
        "controllers": [
          "whm-mail-server-dynamic-107"
        ]
      },
      {
        "line": 146,
        "column": 105,
        "method": "querySelector",
        "argument": "'[data-whm-mail-server-fact=\"' + key + '\"]'",
        "classification": "finite-conditional-required",
        "controllers": [
          "whm-mail-server-dynamic-121"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-mailbox-maintenance-client.ts",
    "sha256": "d777a3492cad4166fdb7d3f417777e7cc683ff4f60356c0aa3d937a649cf60c9",
    "sites": [
      {
        "line": 74,
        "column": 102,
        "method": "querySelector",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "whm-mailbox-maintenance-forwarded"
        ]
      },
      {
        "line": 101,
        "column": 122,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-metering-client.ts",
    "sha256": "755407298bae789d18d0567110d7c6485d576361ae32fbe085d5694576befd24",
    "sites": [
      {
        "line": 147,
        "column": 90,
        "method": "querySelector",
        "argument": "'[data-whm-metering-fact=\"' + key + '\"]'",
        "classification": "finite-conditional-required",
        "controllers": [
          "whm-metering-dynamic-58"
        ]
      },
      {
        "line": 149,
        "column": 52,
        "method": "querySelector",
        "argument": "'[data-whm-metering-rows=\"' + table + '\"]'",
        "classification": "finite-conditional-required",
        "controllers": [
          "whm-metering-dynamic-60"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-monitoring-alerts-client.ts",
    "sha256": "9a5013c39b4c05edddaff56b842f1ce886b55fc622a52bb3fc738cc4cfa7c9f3",
    "sites": [
      {
        "line": 118,
        "column": 104,
        "method": "querySelector",
        "argument": "'[data-whm-alerts-' + name + ']'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-monitoring-alerts-dynamic-112"
        ]
      },
      {
        "line": 125,
        "column": 108,
        "method": "querySelector",
        "argument": "'[data-whm-alerts-' + name + ']'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-monitoring-alerts-dynamic-119"
        ]
      },
      {
        "line": 128,
        "column": 114,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 138,
        "column": 114,
        "method": "querySelector",
        "argument": "'[data-whm-alerts-fact=\"' + key + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-monitoring-alerts-dynamic-128"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-monitoring-client.ts",
    "sha256": "6a2e22e8bdcba2e295110829afc6c91e8592361561c6673f07a49cc2a777910c",
    "sites": [
      {
        "line": 150,
        "column": 91,
        "method": "querySelector",
        "argument": "'[data-whm-monitoring-' + name + ']'",
        "classification": "finite-conditional-required",
        "controllers": [
          "whm-monitoring-dynamic-118"
        ]
      },
      {
        "line": 181,
        "column": 121,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 403,
        "column": 44,
        "method": "querySelector",
        "argument": "'[data-whm-monitoring-chart=\"' + metric + '\"] figcaption'",
        "classification": "finite-conditional-required",
        "controllers": [
          "whm-monitoring-dynamic-340"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-network-client.ts",
    "sha256": "2a665801efcd2ac592d1031b66a8d6faf6d78d39758b8c083ec28819bc0fdac9",
    "sites": []
  },
  {
    "path": "apps/web/src/whm-panel-branding-client.ts",
    "sha256": "23040176e6c521a41eafe13f358c86db19bde5b18012790221f50c615b9498ab",
    "sites": [
      {
        "line": 38,
        "column": 90,
        "method": "querySelector",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "whm-panel-branding-forwarded"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-panel-data-client.ts",
    "sha256": "93e204679d107fcfb24dde1526b61c3dfc235ee767255bea8039929af61f164c",
    "sites": [
      {
        "line": 43,
        "column": 145,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-panel-notifications-client.ts",
    "sha256": "801793a6e7a80b436da13a24e69e9e1057798e79352ecdb13ad189e0abea2d3e",
    "sites": [
      {
        "line": 60,
        "column": 90,
        "method": "querySelector",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "whm-panel-notifications-forwarded"
        ]
      },
      {
        "line": 83,
        "column": 148,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 94,
        "column": 100,
        "method": "querySelector",
        "argument": "'[data-whm-notifications-field=\"' + key + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-panel-notifications-dynamic-71"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-panel-settings-client.ts",
    "sha256": "104c8b82bba5bed8886bb15c370253ef885663951a3876bb76eca106d4d0478b",
    "sites": [
      {
        "line": 30,
        "column": 90,
        "method": "querySelector",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "whm-panel-settings-forwarded"
        ]
      },
      {
        "line": 39,
        "column": 121,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-panel-tokens-client.ts",
    "sha256": "3052061f24ca6c3cfb7539ca0a13f06ec065cdb3ae64d7c32cab2f3f460e0de2",
    "sites": [
      {
        "line": 56,
        "column": 90,
        "method": "querySelector",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "whm-panel-tokens-forwarded"
        ]
      },
      {
        "line": 85,
        "column": 141,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-php-client.ts",
    "sha256": "dd1c0ab2ce139f9ca57d3809a74f65e6969c34a046cfe2c3fc059a578e47d8ed",
    "sites": [
      {
        "line": 143,
        "column": 102,
        "method": "querySelector",
        "argument": "'[name=\"' + name + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-php-dynamic-91"
        ]
      },
      {
        "line": 158,
        "column": 64,
        "method": "querySelectorAll",
        "argument": "selector",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "whm-php-workspace-controls"
        ]
      },
      {
        "line": 194,
        "column": 450,
        "method": "querySelectorAll",
        "argument": "'[name=\"' + name + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-php-dynamic-91",
          "whm-php-dynamic-201",
          "whm-php-dynamic-248",
          "whm-php-dynamic-276",
          "whm-php-workspace-controls"
        ]
      },
      {
        "line": 195,
        "column": 258,
        "method": "querySelectorAll",
        "argument": "'[data-php-action=\"' + name + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-php-dynamic-141"
        ]
      },
      {
        "line": 329,
        "column": 65,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 330,
        "column": 100,
        "method": "querySelector",
        "argument": "'[data-php-action=\"' + name + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-php-dynamic-141"
        ]
      },
      {
        "line": 335,
        "column": 54,
        "method": "querySelector",
        "argument": "'[data-whm-detail-section=\"' + section + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-php-dynamic-144"
        ]
      },
      {
        "line": 442,
        "column": 186,
        "method": "querySelector",
        "argument": "'[name=\"' + name + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-php-dynamic-201",
          "whm-php-dynamic-248"
        ]
      },
      {
        "line": 455,
        "column": 60,
        "method": "querySelector",
        "argument": "'[name=\"' + name + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-php-dynamic-201",
          "whm-php-dynamic-248"
        ]
      },
      {
        "line": 597,
        "column": 91,
        "method": "querySelector",
        "argument": "'[name=\"' + name + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-php-dynamic-201",
          "whm-php-dynamic-248"
        ]
      },
      {
        "line": 624,
        "column": 176,
        "method": "querySelector",
        "argument": "'[name=\"' + name + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-php-dynamic-276"
        ]
      },
      {
        "line": 630,
        "column": 95,
        "method": "querySelector",
        "argument": "'[name=\"php-exception-' + fn + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-php-dynamic-282"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-preferences-client.ts",
    "sha256": "6ed640633e558e5e330505f25db1515cf76f4a7d941f54b832ab7ef641018558",
    "sites": [
      {
        "line": 33,
        "column": 90,
        "method": "querySelector",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "whm-preferences-forwarded"
        ]
      },
      {
        "line": 40,
        "column": 146,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-repair-client.ts",
    "sha256": "6cab0b2890e298eb0f72b5a0a4ba04b51969d7f4e4b6e5ba919f63db052e977b",
    "sites": [
      {
        "line": 89,
        "column": 91,
        "method": "querySelector",
        "argument": "'[data-whm-repair-' + name + ']'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-repair-dynamic-84"
        ]
      },
      {
        "line": 96,
        "column": 110,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-security-client.ts",
    "sha256": "94189ca730caa3703d9c7e7e6d744747f7f5c29bcf581bb856f896dd89fd64d4",
    "sites": [
      {
        "line": 25,
        "column": 64,
        "method": "querySelectorAll",
        "argument": "selector",
        "classification": "finite-owned-typed-control-selector",
        "controllers": [
          "whm-security-evidence"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-security-tools-client.ts",
    "sha256": "9df26ad07922854d27c47a60a2669e8b5ab75e1b87fdd03037fb0ccdbcb4650c",
    "sites": [
      {
        "line": 105,
        "column": 102,
        "method": "querySelector",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "security-tools-antivirus",
          "security-tools-intrusion",
          "security-tools-isolation"
        ]
      },
      {
        "line": 112,
        "column": 117,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-server-health-client.ts",
    "sha256": "2b0e15da321f5113ba368220fa7c4c2e54eac4f127ccd7ffd8470764eecf30a4",
    "sites": [
      {
        "line": 123,
        "column": 91,
        "method": "querySelector",
        "argument": "'[data-whm-server-health-' + name + ']'",
        "classification": "finite-conditional-required",
        "controllers": [
          "whm-server-health-dynamic-116"
        ]
      },
      {
        "line": 321,
        "column": 88,
        "method": "querySelector",
        "argument": "'[data-whm-server-health-account=\"' + account.username + '\"]'",
        "classification": "runtime-generated-optional",
        "controllers": [
          "whm-server-health-dynamic-299"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-server-observation-client.ts",
    "sha256": "f0a6fa66573c440e58a7a482c35ef8a79e98db98fb9d314296ecbad9a524b5f9",
    "sites": [
      {
        "line": 118,
        "column": 91,
        "method": "querySelector",
        "argument": "'[data-whm-server-observation-' + name + ']'",
        "classification": "finite-conditional-required",
        "controllers": [
          "whm-server-observation-dynamic-116"
        ]
      },
      {
        "line": 119,
        "column": 90,
        "method": "querySelector",
        "argument": "'[data-whm-server-observation-' + marker + ']'",
        "classification": "finite-conditional-required",
        "controllers": [
          "whm-server-observation-dynamic-117"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-service-detail-client.ts",
    "sha256": "deda3dcf3d8e3a0154b79c0d95c9268f73e68b07d1aedda5eefa8bb5070246d6",
    "sites": [
      {
        "line": 114,
        "column": 137,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 139,
        "column": 110,
        "method": "querySelector",
        "argument": "'[data-whm-service-detail-fact=\"' + key + '\"]'",
        "classification": "finite-conditional-required",
        "controllers": [
          "whm-service-detail-dynamic-108"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-service-manager-client.ts",
    "sha256": "7cd018cdec58febf4da55513556bc6258fbd2c5e5bf1c82e56a6c8b4fe611c05",
    "sites": [
      {
        "line": 51,
        "column": 88,
        "method": "querySelector",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "whm-service-manager-forwarded"
        ]
      },
      {
        "line": 60,
        "column": 193,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-software-center-client.ts",
    "sha256": "c275edaeb1021f5c65bfff8d609d438a54b223def4ad0cb1a542830b823d6421",
    "sites": [
      {
        "line": 84,
        "column": 88,
        "method": "querySelector",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "whm-software-center-forwarded"
        ]
      },
      {
        "line": 100,
        "column": 202,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-ssh-client.ts",
    "sha256": "b5d3170f8f12200071b9b82c825bf4928ac55eeb5db05fe640623ea4c64561f0",
    "sites": [
      {
        "line": 44,
        "column": 187,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 44,
        "column": 213,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 65,
        "column": 64,
        "method": "querySelectorAll",
        "argument": "selector",
        "classification": "finite-owned-typed-control-selector",
        "controllers": [
          "whm-ssh-workspace"
        ]
      },
      {
        "line": 99,
        "column": 199,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-ssl-client.ts",
    "sha256": "d7329c2df7caa3d2021e9edfb135532c59fdae7539b4d16a2b5ab4a99faeb5b2",
    "sites": [
      {
        "line": 81,
        "column": 86,
        "method": "querySelector",
        "argument": "'[data-ssl-' + key + ']'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-ssl-dynamic-75"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-ssl-install-client.ts",
    "sha256": "f95e9741c9efaf561c9ecd7405868c459bd87262059a6da826526820e22311ae",
    "sites": [
      {
        "line": 114,
        "column": 86,
        "method": "querySelector",
        "argument": "'[data-ssl-install-' + key + ']'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-ssl-install-dynamic-108"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-ssl-observations-client.ts",
    "sha256": "81b3a1f6d6d745e5227dd78dfca9d486adb6f48733e616fe264c090da8cb8a1b",
    "sites": [
      {
        "line": 70,
        "column": 133,
        "method": "querySelector",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "whm-ssl-observations-forwarded"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-support-client.ts",
    "sha256": "de28d83d41595892af86c87b37d35c5efea976dd1ee202246c5d3775e0166276",
    "sites": [
      {
        "line": 87,
        "column": 90,
        "method": "querySelector",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "whm-support-forwarded"
        ]
      },
      {
        "line": 118,
        "column": 86,
        "method": "querySelector",
        "argument": "'[data-whm-support-fact=\"' + key + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-support-dynamic-93"
        ]
      },
      {
        "line": 121,
        "column": 39,
        "method": "querySelector",
        "argument": "'[data-whm-support-' + marker + ']'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-support-dynamic-96"
        ]
      },
      {
        "line": 159,
        "column": 28,
        "method": "querySelector",
        "argument": "'[data-whm-support-' + marker + ']'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-support-dynamic-134"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-traffic-client.ts",
    "sha256": "5b9beca3c99a72b69f5774e33d17a99bb9ce08722b71a78f3e0f9cda04b8efb5",
    "sites": [
      {
        "line": 37,
        "column": 64,
        "method": "querySelector",
        "argument": "'[data-traffic-table=\"' + key + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-traffic-dynamic-35"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-transfer-client.ts",
    "sha256": "d347d86e1c3703554b3a662531ed8526f663577fcebfffb870594f6d90cd7d94",
    "sites": [
      {
        "line": 45,
        "column": 90,
        "method": "querySelector",
        "argument": "'[data-transfer-field=\"' + id + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-transfer-dynamic-28"
        ]
      },
      {
        "line": 46,
        "column": 95,
        "method": "querySelector",
        "argument": "'[data-transfer-' + name + ']'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-transfer-dynamic-29"
        ]
      },
      {
        "line": 153,
        "column": 64,
        "method": "querySelectorAll",
        "argument": "selector",
        "classification": "finite-helper-or-variant-selector",
        "controllers": [
          "whm-transfer-dynamic-28",
          "whm-transfer-dynamic-29",
          "whm-transfer-workspace-controls"
        ]
      },
      {
        "line": 368,
        "column": 65,
        "method": "querySelector",
        "argument": "`[data-transfer-import-${key}]`",
        "classification": "finite-owning-page-projection",
        "controllers": [
          "whm-transfer-import-projections"
        ]
      },
      {
        "line": 368,
        "column": 125,
        "method": "querySelector",
        "argument": "`[data-transfer-import-part=\"${key}\"] tbody`",
        "classification": "finite-owning-page-projection",
        "controllers": [
          "whm-transfer-import-projections"
        ]
      },
      {
        "line": 517,
        "column": 41,
        "method": "querySelector",
        "argument": "'[' + hook + ']'",
        "classification": "finite-owning-page-projection",
        "controllers": [
          "whm-transfer-dynamic-213"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-trusted-proxies-client.ts",
    "sha256": "a953a9955d8c02c9a8b17ff563e8ea3686aebdd8d6062ff7dc509b656e2f3b2c",
    "sites": [
      {
        "line": 36,
        "column": 90,
        "method": "querySelector",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "whm-trusted-proxies-forwarded"
        ]
      },
      {
        "line": 42,
        "column": 149,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-updates-client.ts",
    "sha256": "603f3bc5135218da693846881d68baff14abd3b24fa0b8cf3a79e14810c247d5",
    "sites": [
      {
        "line": 63,
        "column": 101,
        "method": "querySelector",
        "argument": "'[data-whm-updates-action=\"' + key + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-updates-dynamic-58"
        ]
      },
      {
        "line": 68,
        "column": 110,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      },
      {
        "line": 87,
        "column": 105,
        "method": "querySelector",
        "argument": "'[data-whm-updates-fact=\"' + key + '\"]'",
        "classification": "finite-source-classified",
        "controllers": [
          "whm-updates-dynamic-83"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-upgrade-client.ts",
    "sha256": "f1ee58acd1fe872b6a695ac42728cd494d33ab79f92a94baff8393755985b3a3",
    "sites": [
      {
        "line": 190,
        "column": 92,
        "method": "querySelector",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "whm-upgrade-forwarded"
        ]
      },
      {
        "line": 199,
        "column": 115,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-web-server-client.ts",
    "sha256": "0f7e75a50c05a16f645e38c9354fbae706744333978a811809d717ab2dff2da2",
    "sites": [
      {
        "line": 92,
        "column": 64,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/whm-whmcs-client.ts",
    "sha256": "df46cf95a9f1c93f688a9146e6b95954ef375462cd7ab4fabbae22b618d336b2",
    "sites": [
      {
        "line": 65,
        "column": 90,
        "method": "querySelector",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "whm-whmcs-forwarded"
        ]
      },
      {
        "line": 80,
        "column": 166,
        "method": "closest",
        "argument": "denied",
        "classification": "literal-ineligibility-ancestor-policy",
        "controllers": [
          "ancestor-eligibility-policy"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/workspace-view-templates.ts",
    "sha256": "b255eee649e6f2a7ff7924bdf09471ae5391851dc4454ed628194c3bc78a385e",
    "sites": [
      {
        "line": 29,
        "column": 37,
        "method": "matches",
        "argument": "selector",
        "classification": "validated-unique-clone-action",
        "controllers": [
          "account-filters",
          "acct-templates",
          "acct-transfer-credentials",
          "approved-host-services",
          "ops-file-sharing-dynamic-48",
          "ops-file-sharing-dynamic-57",
          "ops-integrations-dynamic-48",
          "ops-integrations-dynamic-56",
          "ops-nodes-dynamic-36",
          "ops-nodes-dynamic-37",
          "ops-nodes-dynamic-47",
          "sw-addon-services",
          "sw-containers-dynamic-114",
          "sw-containers-list",
          "sw-deployments-dynamic-43",
          "whm-backup-destinations-dynamic-43",
          "whm-backup-files-dynamic-80",
          "whm-firewall-dynamic-117",
          "whm-firewall-dynamic-164",
          "whm-firewall-dynamic-172",
          "whm-firewall-dynamic-175",
          "whm-ips",
          "whm-service-manager-forwarded",
          "whm-transfer-dynamic-213",
          "whm-transfer-dynamic-28",
          "whm-transfer-dynamic-29",
          "whm-transfer-import-projections",
          "whm-updates-dynamic-58",
          "whm-updates-dynamic-83"
        ]
      },
      {
        "line": 29,
        "column": 101,
        "method": "querySelectorAll",
        "argument": "selector",
        "classification": "validated-unique-clone-action",
        "controllers": [
          "account-filters",
          "acct-templates",
          "acct-transfer-credentials",
          "approved-host-services",
          "ops-file-sharing-dynamic-48",
          "ops-file-sharing-dynamic-57",
          "ops-integrations-dynamic-48",
          "ops-integrations-dynamic-56",
          "ops-nodes-dynamic-36",
          "ops-nodes-dynamic-37",
          "ops-nodes-dynamic-47",
          "sw-addon-services",
          "sw-containers-dynamic-114",
          "sw-containers-list",
          "sw-deployments-dynamic-43",
          "whm-backup-destinations-dynamic-43",
          "whm-backup-files-dynamic-80",
          "whm-firewall-dynamic-117",
          "whm-firewall-dynamic-164",
          "whm-firewall-dynamic-172",
          "whm-firewall-dynamic-175",
          "whm-ips",
          "whm-service-manager-forwarded",
          "whm-transfer-dynamic-213",
          "whm-transfer-dynamic-28",
          "whm-transfer-dynamic-29",
          "whm-transfer-import-projections",
          "whm-updates-dynamic-58",
          "whm-updates-dynamic-83"
        ]
      }
    ]
  },
  {
    "path": "apps/web/src/ws-client.ts",
    "sha256": "e3d66fdfefafa0c5866e00dfca6283769cc38b6bd4dd4f6f61ab6a4f02b2b904",
    "sites": [
      {
        "line": 505,
        "column": 41,
        "method": "querySelector",
        "argument": "'[data-stage=\"' + event.data.stage + '\"]'",
        "classification": "source-classified",
        "controllers": [
          "reconcile-stage-projections"
        ]
      },
      {
        "line": 709,
        "column": 51,
        "method": "getElementById",
        "argument": "routeOrId.slice(1)",
        "classification": "source-classified",
        "controllers": [
          "shared-hash-navigation-id"
        ]
      },
      {
        "line": 770,
        "column": 69,
        "method": "querySelectorAll",
        "argument": "'[name=\"' + name + '\"]'",
        "classification": "source-classified",
        "controllers": [
          "account-creation-optional-selection"
        ]
      },
      {
        "line": 1004,
        "column": 63,
        "method": "querySelector",
        "argument": "'[name=\"' + name + '\"]'",
        "classification": "source-classified",
        "controllers": [
          "account-creation-required-values"
        ]
      },
      {
        "line": 1250,
        "column": 77,
        "method": "querySelector",
        "argument": "'[name=\"' + name + '\"]'",
        "classification": "source-classified",
        "controllers": [
          "userdata-config-fields"
        ]
      },
      {
        "line": 1496,
        "column": 43,
        "method": "querySelector",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "mailbox-password-dialog-field",
          "mailbox-quota-dialog-field"
        ]
      },
      {
        "line": 1497,
        "column": 44,
        "method": "querySelector",
        "argument": "'[name=\"' + name + '\"]'",
        "classification": "source-classified",
        "controllers": [
          "mailbox-password-dialog-field",
          "mailbox-quota-dialog-field"
        ]
      },
      {
        "line": 1539,
        "column": 43,
        "method": "querySelector",
        "argument": "selector",
        "classification": "source-classified",
        "controllers": [
          "tool-dialog-root-forwarder"
        ]
      },
      {
        "line": 1657,
        "column": 86,
        "method": "querySelector",
        "argument": "'[name=\"' + key + '\"]'",
        "classification": "source-classified",
        "controllers": [
          "mail-ip-config-fields"
        ]
      },
      {
        "line": 1661,
        "column": 72,
        "method": "querySelector",
        "argument": "'[name=\"' + key + '\"]'",
        "classification": "source-classified",
        "controllers": [
          "mail-ip-config-fields"
        ]
      },
      {
        "line": 1716,
        "column": 60,
        "method": "querySelector",
        "argument": "'[name=\"' + key + '\"]'",
        "classification": "source-classified",
        "controllers": [
          "mail-ip-config-fields"
        ]
      }
    ]
  }
]
