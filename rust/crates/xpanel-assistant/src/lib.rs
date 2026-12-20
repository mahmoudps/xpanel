//! The xWHM server assistant.
//!
//! An operator connects an AI provider (Anthropic Claude, OpenAI, DeepSeek or Google Gemini) and
//! gives the assistant roles ([`specialty`]). A run talks to the provider and calls the panel's
//! own API through the MCP catalog tools, with a short-lived API token that inherits the
//! operator's role and only the scopes the operator chose; the server authorizes and audits each
//! call as it does any other. [`gate`] decides what the model may do on its own: reads run,
//! allow-listed low-risk writes run in Fix and Autorun runs, and every other change becomes a
//! [`run::Proposal`] a person approves. [`redact`] keeps secrets out of what the provider, the
//! transcript and the audit log see. [`consult`] is the single question Hermes may ask the same
//! provider.
//!
//! This crate holds no I/O: the API supplies the [`run::Host`].

pub mod consult;
pub mod gate;
pub mod prompt;
pub mod provider;
pub mod redact;
pub mod review;
pub mod run;
pub mod settings;
pub mod specialty;

#[cfg(test)]
mod tests;
