//! The client inputs that put a database the adoption moved to its xPanel name back under its old
//! name, from wherever the move stopped: one text for the adoption program (`xpanel-agent
//! inplace-adopt`, when a move fails part way) and the rollback ([`super::model::Undo::Database`]),
//! so both put back the same. Each input checks what is already true, so a put-back that stopped
//! runs again; each runs as its own client session, so a definition's SQL mode and time zone hold
//! for it alone.

use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_os::db::{quote_ident, quote_string};

use super::model::{DatabaseMove, Definition, DefinitionKind, Grantee};

/// Ends each definition in the client's input; a definition never holds it. The client reads no
/// more than 15 bytes of it: the rest of a longer one would begin the next statement.
pub const DELIMITER: &str = "$xpanel_move$";
const _: () = assert!(DELIMITER.len() <= 15);

/// Which of the two databases exist and the tables (views aside) each holds.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Tables {
    pub from: Option<Vec<String>>,
    pub to: Option<Vec<String>>,
}

/// The query [`tables_of`] reads.
pub fn tables_query(m: &DatabaseMove) -> Result<String> {
    let (o, n) = (quote_string(&m.from)?, quote_string(&m.to)?);
    Ok(format!(
        "SELECT 'schema', SCHEMA_NAME FROM information_schema.SCHEMATA WHERE SCHEMA_NAME IN ({o}, {n});\n\
         SELECT 'table', TABLE_SCHEMA, TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA IN ({o}, {n}) AND TABLE_TYPE <> 'VIEW' ORDER BY TABLE_NAME;\n"
    ))
}

/// The answer of [`tables_query`].
pub fn tables_of(m: &DatabaseMove, rows: &[Vec<String>]) -> Tables {
    let mut out = Tables::default();
    for row in rows {
        let (Some(tag), Some(schema)) = (row.first(), row.get(1)) else {
            continue;
        };
        let side = if *schema == m.from {
            &mut out.from
        } else if *schema == m.to {
            &mut out.to
        } else {
            continue;
        };
        let tables = side.get_or_insert_with(Vec::new);
        if tag == "table" {
            tables.push(row.get(2).cloned().unwrap_or_default());
        }
    }
    out
}

/// The old database again with its character set and collation, the triggers of the new one
/// dropped (a table with triggers cannot move to another database), the tables `now` shows moved
/// renamed back, each definition made again from its `SHOW CREATE` text under the SQL mode and
/// time zone it was made with, and the grants on the old name with those on the new one removed.
/// Then [`drop_moved`].
pub fn put_back(m: &DatabaseMove, now: &Tables) -> Result<Vec<String>> {
    let (qo, qn) = (quote_ident(&m.from)?, quote_ident(&m.to)?);
    let mut out = vec![format!(
        "CREATE DATABASE IF NOT EXISTS {qo} CHARACTER SET {} COLLATE {};",
        charset_word(&m.charset)?,
        charset_word(&m.collation)?
    )];
    if now.to.is_some() {
        let triggers = drop_triggers(m, &qn)?;
        if !triggers.is_empty() {
            out.push(triggers);
        }
    }
    let moved: Vec<&String> = m
        .tables
        .iter()
        .filter(|t| now.to.iter().flatten().any(|n| n == *t))
        .collect();
    if !moved.is_empty() {
        let pairs = moved
            .iter()
            .map(|t| {
                let name = quote_ident(t)?;
                Ok(format!("{qn}.{name} TO {qo}.{name}"))
            })
            .collect::<Result<Vec<_>>>()?;
        out.push(format!("RENAME TABLE {};", pairs.join(", ")));
    }
    for d in &m.definitions {
        out.push(definition_script(&m.from, d, &d.text)?);
    }
    if !m.grants.is_empty() {
        out.push(format!(
            "{};\n{}",
            m.grants.join(";\n"),
            forget_grants(&m.to, &m.grantees)?
        ));
    }
    Ok(out)
}

/// Drops the new database and its definer once `now` shows it holds no table; refused while it
/// holds one.
pub fn drop_moved(m: &DatabaseMove, now: &Tables) -> Result<String> {
    if now.to.as_ref().is_some_and(|t| !t.is_empty()) {
        let to = &m.to;
        return Err(XpanelError::new(
            ErrorCode::Conflict,
            format!("database {to} still holds tables; it was not dropped"),
        ));
    }
    Ok(format!(
        "DROP DATABASE IF EXISTS {};\nDROP USER IF EXISTS {};",
        quote_ident(&m.to)?,
        definer(&m.to)?
    ))
}

/// The client input that makes `definition` with `text` in `db`, under the SQL mode and time zone
/// it was made with: a view replaced, anything else dropped and made again.
pub fn definition_script(db: &str, definition: &Definition, text: &str) -> Result<String> {
    let mut out = String::new();
    if let Some(mode) = &definition.sql_mode {
        out.push_str(&format!(
            "SET SESSION sql_mode = {};\n",
            quote_string(mode)?
        ));
    }
    if let Some(zone) = &definition.time_zone {
        out.push_str(&format!(
            "SET SESSION time_zone = {};\n",
            quote_string(zone)?
        ));
    }
    out.push_str(&format!(
        "USE {};\nDELIMITER {DELIMITER}\n",
        quote_ident(db)?
    ));
    if definition.kind == DefinitionKind::View {
        let body = text.strip_prefix("CREATE ").unwrap_or(text);
        out.push_str(&format!("CREATE OR REPLACE {body}{DELIMITER}\n"));
    } else {
        out.push_str(&format!(
            "DROP {} IF EXISTS {}{DELIMITER}\n{text}{DELIMITER}\n",
            definition.kind.sql(),
            quote_ident(&definition.name)?
        ));
    }
    out.push_str("DELIMITER ;\n");
    Ok(out)
}

/// Drops in `schema` (quoted) each trigger of the move.
pub fn drop_triggers(m: &DatabaseMove, schema: &str) -> Result<String> {
    let mut out = String::new();
    for d in m
        .definitions
        .iter()
        .filter(|d| d.kind == DefinitionKind::Trigger)
    {
        out.push_str(&format!(
            "DROP TRIGGER IF EXISTS {schema}.{};\n",
            quote_ident(&d.name)?
        ));
    }
    Ok(out)
}

/// Removes what `grantees` were granted on `db` by name, then reloads the grant tables.
pub fn forget_grants(db: &str, grantees: &[Grantee]) -> Result<String> {
    let (name, exact) = (quote_string(db)?, quote_string(&pattern(db))?);
    let mut sql = String::new();
    for grantee in grantees {
        let who = format!(
            "User = {} AND Host = {}",
            quote_string(&grantee.user)?,
            quote_string(&grantee.host)?
        );
        sql.push_str(&format!(
            "DELETE FROM mysql.db WHERE Db IN ({name}, {exact}) AND {who};\n"
        ));
        for table in ["tables_priv", "columns_priv", "procs_priv"] {
            sql.push_str(&format!(
                "DELETE FROM mysql.{table} WHERE Db = {name} AND {who};\n"
            ));
        }
    }
    sql.push_str("FLUSH PRIVILEGES;");
    Ok(sql)
}

/// The locked user the definitions of the new database `db` run as.
pub fn definer(db: &str) -> Result<String> {
    Ok(format!(
        "{}@'localhost'",
        quote_string(&xpanel_os::db::definer_user(db))?
    ))
}

/// `name` as a pattern of `mysql.db`, where `_` and `%` match any character.
pub fn pattern(name: &str) -> String {
    name.replace('\\', "\\\\")
        .replace('_', "\\_")
        .replace('%', "\\%")
}

/// A character set or collation name as the server gives it: a word, never a statement.
pub fn charset_word(value: &str) -> Result<&str> {
    if !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        Ok(value)
    } else {
        Err(XpanelError::new(
            ErrorCode::Validation,
            "the database server named a character set this move cannot use",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn moved() -> DatabaseMove {
        DatabaseMove {
            from: "bob_wp".into(),
            to: "bob_site".into(),
            charset: "utf8mb4".into(),
            collation: "utf8mb4_unicode_ci".into(),
            tables: vec!["wp_posts".into(), "wp_users".into()],
            definitions: vec![
                Definition {
                    kind: DefinitionKind::Procedure,
                    name: "count_posts".into(),
                    sql_mode: Some("STRICT_TRANS_TABLES".into()),
                    time_zone: None,
                    text: "CREATE DEFINER=`bob`@`localhost` PROCEDURE `count_posts`() SELECT 1"
                        .into(),
                },
                Definition {
                    kind: DefinitionKind::View,
                    name: "recent".into(),
                    sql_mode: None,
                    time_zone: None,
                    text: "CREATE ALGORITHM=UNDEFINED VIEW `recent` AS select 1".into(),
                },
                Definition {
                    kind: DefinitionKind::Event,
                    name: "purge".into(),
                    sql_mode: Some("".into()),
                    time_zone: Some("+03:00".into()),
                    text: "CREATE DEFINER=`bob`@`localhost` EVENT `purge` ON SCHEDULE EVERY 1 DAY DO SELECT 1"
                        .into(),
                },
                Definition {
                    kind: DefinitionKind::Trigger,
                    name: "t1".into(),
                    sql_mode: None,
                    time_zone: None,
                    text: "CREATE DEFINER=`bob`@`localhost` TRIGGER `t1` BEFORE INSERT ON `wp_posts` FOR EACH ROW SET NEW.id = NEW.id"
                        .into(),
                },
            ],
            grants: vec!["GRANT ALL PRIVILEGES ON `bob\\_wp`.* TO `bob`@`localhost`".into()],
            grantees: vec![Grantee {
                user: "bob".into(),
                host: "localhost".into(),
            }],
        }
    }

    #[test]
    fn a_put_back_makes_the_old_database_again_as_it_was_and_drops_the_new_one_only_when_empty() {
        let m = moved();
        let rows: Vec<Vec<String>> = [
            "schema\tbob_site",
            "table\tbob_site\twp_posts",
            "table\tbob_site\twp_users",
        ]
        .iter()
        .map(|l| l.split('\t').map(str::to_owned).collect())
        .collect();
        let now = tables_of(&m, &rows);
        assert_eq!(now.from, None);
        let inputs = put_back(&m, &now).unwrap();
        assert_eq!(
            inputs,
            [
                "CREATE DATABASE IF NOT EXISTS `bob_wp` CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;",
                "DROP TRIGGER IF EXISTS `bob_site`.`t1`;\n",
                "RENAME TABLE `bob_site`.`wp_posts` TO `bob_wp`.`wp_posts`, `bob_site`.`wp_users` TO `bob_wp`.`wp_users`;",
                "SET SESSION sql_mode = 'STRICT_TRANS_TABLES';\nUSE `bob_wp`;\nDELIMITER $xpanel_move$\n\
                 DROP PROCEDURE IF EXISTS `count_posts`$xpanel_move$\n\
                 CREATE DEFINER=`bob`@`localhost` PROCEDURE `count_posts`() SELECT 1$xpanel_move$\nDELIMITER ;\n",
                "USE `bob_wp`;\nDELIMITER $xpanel_move$\n\
                 CREATE OR REPLACE ALGORITHM=UNDEFINED VIEW `recent` AS select 1$xpanel_move$\nDELIMITER ;\n",
                "SET SESSION sql_mode = '';\nSET SESSION time_zone = '+03:00';\nUSE `bob_wp`;\n\
                 DELIMITER $xpanel_move$\nDROP EVENT IF EXISTS `purge`$xpanel_move$\n\
                 CREATE DEFINER=`bob`@`localhost` EVENT `purge` ON SCHEDULE EVERY 1 DAY DO SELECT 1$xpanel_move$\nDELIMITER ;\n",
                "USE `bob_wp`;\nDELIMITER $xpanel_move$\nDROP TRIGGER IF EXISTS `t1`$xpanel_move$\n\
                 CREATE DEFINER=`bob`@`localhost` TRIGGER `t1` BEFORE INSERT ON `wp_posts` FOR EACH ROW SET NEW.id = NEW.id$xpanel_move$\nDELIMITER ;\n",
                "GRANT ALL PRIVILEGES ON `bob\\_wp`.* TO `bob`@`localhost`;\n\
                 DELETE FROM mysql.db WHERE Db IN ('bob_site', 'bob\\\\_site') AND User = 'bob' AND Host = 'localhost';\n\
                 DELETE FROM mysql.tables_priv WHERE Db = 'bob_site' AND User = 'bob' AND Host = 'localhost';\n\
                 DELETE FROM mysql.columns_priv WHERE Db = 'bob_site' AND User = 'bob' AND Host = 'localhost';\n\
                 DELETE FROM mysql.procs_priv WHERE Db = 'bob_site' AND User = 'bob' AND Host = 'localhost';\n\
                 FLUSH PRIVILEGES;",
            ]
        );
        assert!(
            inputs
                .iter()
                .all(|i| !i.contains("CREATE OR REPLACE DEFINER"))
        );
        assert_eq!(drop_moved(&m, &now).unwrap_err().code, ErrorCode::Conflict);
        let emptied = Tables {
            from: Some(m.tables.clone()),
            to: Some(Vec::new()),
        };
        assert_eq!(
            drop_moved(&m, &emptied).unwrap(),
            "DROP DATABASE IF EXISTS `bob_site`;\nDROP USER IF EXISTS 'bob_site.definer'@'localhost';"
        );
        // Run again once everything is back, it renames nothing.
        assert!(
            put_back(&m, &emptied)
                .unwrap()
                .iter()
                .all(|i| !i.starts_with("RENAME"))
        );
        let mut bad = m.clone();
        bad.collation = "x; DROP DATABASE y".into();
        assert!(put_back(&bad, &now).is_err());
    }
}
