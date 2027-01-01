//! A copy of a site gets its own database, address and folder, and never writes into the live one.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use xpanel_account_files::readdress::{Move, Renamed};
use xpanel_account_files::site_copy::{Look, Settle, look, settle};

struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("site-copy-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.0.join(path)).unwrap()
    }

    fn look(&self, folder: &str, databases: &[&str]) -> xpanel_account_files::site_copy::Looked {
        look(&Look {
            home: self.0.clone(),
            folder: self.0.join(folder),
            spared: vec![self.0.join(folder).join("other")],
            databases: databases.iter().map(|d| (*d).to_owned()).collect(),
        })
        .unwrap()
    }

    fn settle(&self) -> xpanel_account_files::site_copy::Settled {
        let path = |name: &str| self.0.join(name).to_string_lossy().into_owned();
        settle(&Settle {
            change: Move {
                hosts: vec![Renamed {
                    from: "shop.example".into(),
                    to: "copy.shop.example".into(),
                }],
                to_https: true,
                folders: vec![Renamed {
                    from: path("live"),
                    to: path("copy"),
                }],
            },
            databases: vec![Renamed {
                from: "ann_shop".into(),
                to: "ann_copy".into(),
            }],
            spared: vec![self.0.join("copy/other")],
        })
        .unwrap()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const CONFIG: &str = "<?php\ndefine('DB_NAME', 'ann_shop');\ndefine('DB_USER', 'ann_shop');\n";

#[test]
fn a_site_names_its_databases_and_its_data_folder() {
    let home = Home::new();
    home.write(
        "live/app/config/parameters.php",
        "'database_name' => 'ann_shop',",
    );
    home.write(
        "live/other/wp-config.php",
        "define('DB_NAME', 'ann_other');",
    );
    home.write(
        "live/uploads/config.php",
        "define('DB_NAME', 'ann_upload');",
    );
    home.write("data/a", "");
    let data = home.0.join("data").to_string_lossy().into_owned();
    home.write(
        "live/config.php",
        &format!("$CFG->dataroot = '{data}';\n$CFG->dataroot = '/etc';"),
    );
    let found = home.look(
        "live",
        &["ann_shop", "ann_other", "ann_upload", "ann_unused"],
    );
    assert_eq!(found.databases, ["ann_shop"]);
    assert_eq!(found.data_folders, [data]);
}

#[test]
fn settings_and_links_of_the_copy_change_and_the_live_site_does_not() {
    let home = Home::new();
    home.write("shared/wp-config.php", CONFIG);
    fs::set_permissions(
        home.0.join("shared/wp-config.php"),
        fs::Permissions::from_mode(0o640),
    )
    .unwrap();
    home.write("live/a.txt", "live");
    home.write("copy/a.txt", "copy");
    home.write("copy/.htaccess", "Redirect /x https://shop.example/y\n");
    home.write("copy/other/wp-config.php", CONFIG);
    let copy = |name: &str| home.0.join("copy").join(name);
    symlink(home.0.join("shared/wp-config.php"), copy("wp-config.php")).unwrap();
    symlink(home.0.join("live/a.txt"), copy("inside")).unwrap();
    symlink(home.0.join("shared"), copy("outside")).unwrap();

    let done = home.settle();

    assert_eq!(done.settings, [".htaccess", "wp-config.php"]);
    assert_eq!(done.shared, ["outside"]);
    assert!(done.unnamed.is_empty());
    assert_eq!(home.read("shared/wp-config.php"), CONFIG);
    assert_eq!(home.read("copy/other/wp-config.php"), CONFIG);
    assert_eq!(
        home.read("copy/wp-config.php"),
        CONFIG.replacen("ann_shop", "ann_copy", 1)
    );
    let config = fs::symlink_metadata(copy("wp-config.php")).unwrap();
    assert!(config.is_file());
    assert_eq!(config.permissions().mode() & 0o777, 0o640);
    assert_eq!(
        home.read("copy/.htaccess"),
        "Redirect /x https://copy.shop.example/y\n"
    );
    assert_eq!(fs::read_link(copy("inside")).unwrap(), copy("a.txt"));
}

#[test]
fn settings_kept_above_the_site_come_into_the_copy_and_a_missing_database_is_named() {
    let home = Home::new();
    home.write("wp-config.php", CONFIG);
    home.write("live/wp-load.php", "");
    home.write("copy/wp-load.php", "");
    assert_eq!(home.look("live", &["ann_shop"]).databases, ["ann_shop"]);
    assert!(home.settle().unnamed.is_empty());
    assert!(home.read("copy/wp-config.php").contains("'ann_copy'"));
    assert_eq!(home.read("wp-config.php"), CONFIG);

    let bare = Home::new();
    bare.write("live/index.php", "");
    bare.write("copy/index.php", "");
    assert_eq!(bare.settle().unnamed, ["ann_copy"]);
    assert!(Path::new(&bare.0.join("copy/index.php")).exists());
}
