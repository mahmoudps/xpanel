//! Supported Linux OS detection (`ubuntu-22.04`, `ubuntu-24.04`, `almalinux-9/10`,
//! `rocky-9/10`, `centos-stream-9/10`) and host service configuration renderers.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use xpanel_core::{ApacheMpm, Engine, OsFamily, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SupportedOsId {
    Ubuntu,
    Centos,
    Almalinux,
    Rocky,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OsRelease {
    pub id: String,
    pub id_like: Vec<String>,
    pub version_id: String,
    pub version_codename: String,
    pub name: String,
    pub pretty_name: String,
    pub platform_id: String,
    pub fields: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SupportedOs {
    pub family: OsFamily,
    pub id: SupportedOsId,
    pub version_id: String,
    pub major: u16,
    pub codename: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallOptions {
    pub engine: Engine,
    pub php_versions: Vec<String>,
    pub with_mail: bool,
    pub with_dns: bool,
    pub with_ftp: bool,
    #[serde(default)]
    pub apache_mpm: Option<ApacheMpm>,
    #[serde(default)]
    pub with_mod_security: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderedFile {
    pub path: String,
    pub content: String,
    pub mode: u32,
}

pub trait OsDetector {
    fn parse_os_release(&self, raw: &str) -> Result<OsRelease>;
    fn classify_release(&self, release: &OsRelease) -> Result<SupportedOs>;
}

pub trait ServiceConfigRenderer {
    fn render_web_config(&self, os: &SupportedOs, opts: &InstallOptions) -> Result<Vec<RenderedFile>>;
}
