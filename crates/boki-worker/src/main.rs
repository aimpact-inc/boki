#![forbid(unsafe_code)]

use std::process::ExitCode;

#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn main() -> ExitCode {
    byok_worker::run(byok_worker::drivers())
}

#[cfg(any(target_os = "ios", target_os = "android"))]
fn main() -> ExitCode {
    ExitCode::SUCCESS
}
