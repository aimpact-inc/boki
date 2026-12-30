#![forbid(unsafe_code)]

use std::process::ExitCode;

#[cfg(target_os = "macos")]
mod managed;

#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn main() -> ExitCode {
    #[cfg(target_os = "macos")]
    if let Some(result) = managed::enter() {
        return match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("Managed worker connection failed: {error}");
                ExitCode::FAILURE
            }
        };
    }
    byok_worker::run(byok_worker::drivers())
}

#[cfg(any(target_os = "ios", target_os = "android"))]
fn main() -> ExitCode {
    ExitCode::SUCCESS
}
