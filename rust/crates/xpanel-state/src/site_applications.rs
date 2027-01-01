//! The applications of the signed index that stand in an account's sites, one record each in
//! [`AccountSetting::WebApps`](crate::paths::AccountSetting::WebApps). The API writes them; the
//! agent reads them when it works on one.

use serde::{Deserialize, Serialize};

/// Where the parts of an application lie that visitors must not reach, below the home.
pub const DATA_ROOT: &str = "application-data";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApplicationDatabase {
    pub name: String,
    pub user: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SiteApplication {
    pub id: String,
    /// Its id in the index.
    pub application: String,
    pub domain_id: String,
    /// The folder below the site's own; empty when it is the whole site.
    pub path: String,
    /// Where its files lie, below the home.
    pub folder: String,
    /// The folder in it that visitors get, when the rest must not be reached by them.
    pub served_folder: Option<String>,
    /// The version that was asked for; the files say which one stands there.
    pub version: String,
    /// The random digits its installation used, some of which name its administration.
    pub secret: String,
    pub database: Option<ApplicationDatabase>,
    /// The scheduled job it needs, once made.
    pub cron_job_id: Option<String>,
    pub created_at: String,
    pub created_by: String,
    /// The last installation, update or removal.
    pub job_id: Option<String>,
}

impl SiteApplication {
    /// Its own folder outside the site, below the home.
    pub fn data_folder(&self) -> String {
        format!("{DATA_ROOT}/{}", self.id)
    }
}
