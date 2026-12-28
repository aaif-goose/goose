//! Commands for tests of the command-based auth flow, where the configured
//! command is spawned directly, without a shell. A bare `echo` cannot serve
//! as such a command because it is a shell builtin on Windows.

/// A command whose stdout is `token`, for tests that assert on the exact
/// credential a provider sends.
#[cfg(unix)]
pub fn fixed_token_command(token: &str) -> (&'static str, Vec<String>) {
    ("sh", vec!["-c".to_string(), format!("echo {token}")])
}

#[cfg(windows)]
pub fn fixed_token_command(token: &str) -> (&'static str, Vec<String>) {
    ("cmd", vec!["/C".to_string(), format!("echo {token}")])
}
