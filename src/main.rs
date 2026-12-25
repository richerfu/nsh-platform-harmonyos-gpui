//! The host half of the external NSH target. The device builds only the library.
#[cfg(not(target_env = "ohos"))]
mod cli;

#[cfg(not(target_env = "ohos"))]
use cli::main;

#[cfg(target_env = "ohos")]
fn main() {}
