#![forbid(unsafe_code)]

use std::process::ExitCode;

#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn main() -> ExitCode {
    let mut drivers = byok_worker::drivers();
    // Boki uses the unified Grok Build driver. Never start the retired Cursor CLI.
    drivers.retain(|driver| driver.descriptor.id.as_str() != "cursor");
    byok_worker::run(drivers)
}

#[cfg(any(target_os = "ios", target_os = "android"))]
fn main() -> ExitCode {
    ExitCode::SUCCESS
}
