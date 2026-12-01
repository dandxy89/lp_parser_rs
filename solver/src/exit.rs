//! Process exit codes shared by the protocol commands and the file subcommands.

/// An internal or solver failure.
pub const INTERNAL: u8 = 1;
/// A usage, input, protocol or unsupported-model error.
pub const USAGE: u8 = 2;
/// The run was interrupted (Ctrl-C) after reporting what it had.
pub const INTERRUPTED: u8 = 130;
