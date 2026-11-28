// ------------ Downloads ------------
// The manifest-driven install, update, repair and verify pipeline, with its queue, extractors and download commands.

pub(crate) mod engine;
pub(crate) mod extract;
pub(crate) mod file_channels;
pub(crate) mod manifest;
pub(crate) mod members;
pub(crate) mod queue;
pub(crate) mod validator;
