// ------------ Downloads ------------
// The manifest-driven install, update, repair and verify pipeline, with its queue, extractors and download commands.

pub(crate) mod commands;
pub(crate) mod engine;
pub(crate) mod extract;
pub(crate) mod install;
pub(crate) mod manifest;
pub(crate) mod members;
pub(crate) mod queue;
pub(crate) mod repair;
pub(crate) mod validator;
