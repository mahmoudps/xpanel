//! Dedicated host-side programs for xPanel (`xpanel-boxtrapper`, `xpanel-list-gate`,
//! `xpanel-host-task`, `xpanel-bind-guard`, and `xpanel-sendmail`).

pub mod bind_guard;
pub mod boxtrapper;
pub mod footer;
pub mod host_task;
pub mod list_gate;
pub mod mail_tls;
pub mod mime;
pub mod notice;
pub mod sendmail;
pub mod site_mail;
