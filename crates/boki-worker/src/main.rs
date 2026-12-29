#![forbid(unsafe_code)]

use std::process::ExitCode;

#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod acp;

#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn main() -> ExitCode {
    let mut drivers = byok_worker::drivers();
    drivers.extend(acp::drivers());
    byok_worker::run(drivers)
}

#[cfg(any(target_os = "ios", target_os = "android"))]
fn main() -> ExitCode {
    ExitCode::SUCCESS
}
