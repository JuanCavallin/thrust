//! Stands in for a slow build step (code generation over the sources, a bundled C library):
//! it sleeps SLOW_BUILD_SECS seconds (default 30) and reruns whenever anything under src/ changes.

use std::{env, thread, time::Duration};

fn main() {
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-env-changed=SLOW_BUILD_SECS");
    let secs = env::var("SLOW_BUILD_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(30);
    thread::sleep(Duration::from_secs(secs));
}
