//! Evidence checker. Not implemented yet.

// All it does is tell its user so.
#[allow(clippy::print_stderr)]
fn main() -> std::process::ExitCode {
    eprintln!("verify-evidence: not implemented yet");
    std::process::ExitCode::FAILURE
}
