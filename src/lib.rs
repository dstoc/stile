// Evaluate validation rules in declaration order and report the first failing invariant.
macro_rules! require {
    ($( $condition:expr => $message:literal $(, $arg:expr)*; )+) => {$(
        if !($condition) { return Err(format!($message $(, $arg)*)); }
    )+};
}

pub mod cli;
pub mod command;
pub mod config;
pub mod interaction;
pub mod ipc;
pub mod model;
pub mod protocol;
pub mod river;
pub mod session;
