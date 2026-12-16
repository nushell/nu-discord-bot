//! Compiles the nushell sandbox (./sandbox) to WebAssembly and places it in
//! OUT_DIR, where src/sandbox.rs embeds it with `include_bytes!`.
//!
//! This means a plain `cargo build` produces one self-contained executable.
//! It needs the WebAssembly target installed once:
//!
//!     rustup target add wasm32-wasip1
//!
//! Set NU_SANDBOX_WASM=<path> to embed a prebuilt nu-sandbox.wasm instead.

use std::env;
use std::path::PathBuf;
use std::process::Command;

const WASM_TARGET: &str = "wasm32-wasip1";

/// Size of the guest's shadow stack (in linear memory). Nushell's parser and
/// evaluator are recursive, and the default 1 MiB is too small for deeply
/// nested code. Overflowing it traps inside the sandbox; it can't escape.
const GUEST_STACK_BYTES: usize = 16 * 1024 * 1024;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let sandbox_dir = manifest_dir.join("sandbox");
    let dest = out_dir.join("nu-sandbox.wasm");

    for path in [
        "sandbox/src",
        "sandbox/files",
        "sandbox/build.rs",
        "sandbox/Cargo.toml",
        "sandbox/Cargo.lock",
    ] {
        println!("cargo:rerun-if-changed={path}");
    }
    println!("cargo:rerun-if-env-changed=NU_SANDBOX_WASM");

    if let Ok(prebuilt) = env::var("NU_SANDBOX_WASM") {
        // Printing rerun-if-changed at all stops cargo watching anything
        // else, so name the prebuilt file too.
        println!("cargo:rerun-if-changed={prebuilt}");
        std::fs::copy(&prebuilt, &dest)
            .unwrap_or_else(|e| panic!("could not copy NU_SANDBOX_WASM={prebuilt}: {e}"));
        return;
    }

    // Build in a separate target directory (sharing the outer build's would
    // deadlock on cargo's lock), but one that is shared between profiles so
    // `cargo build` and `cargo build --release` don't each rebuild it.
    let target_dir = match env::var_os("CARGO_TARGET_DIR").map(PathBuf::from) {
        // Made absolute because the nested cargo below runs in sandbox/ while
        // the copy at the end runs here: a relative path would point them at
        // two different places.
        Some(dir) if dir.is_relative() => manifest_dir.join(dir),
        Some(dir) => dir,
        None => manifest_dir.join("target"),
    }
    .join("nu-sandbox");
    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let rustflags = format!("-C\x1flink-arg=-zstack-size={GUEST_STACK_BYTES}");

    let status = Command::new(cargo)
        .current_dir(&sandbox_dir)
        .args([
            "build",
            "--release",
            "--target",
            WASM_TARGET,
            // Use exactly the versions in sandbox/Cargo.lock.
            "--locked",
            "--target-dir",
        ])
        .arg(&target_dir)
        // Don't leak the outer build's settings into the guest build,
        // including clippy's when this runs under `cargo clippy`.
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("CARGO_BUILD_TARGET")
        .env_remove("RUSTFLAGS")
        .env_remove("RUSTC_WORKSPACE_WRAPPER")
        .env_remove("CLIPPY_ARGS")
        .env("CARGO_ENCODED_RUSTFLAGS", rustflags)
        .status()
        .expect("failed to run cargo to build the nushell sandbox");

    if !status.success() {
        panic!(
            "building the nushell sandbox for {WASM_TARGET} failed. \
             If the error mentions a missing `std`, install the target with: \
             rustup target add {WASM_TARGET}"
        );
    }

    let built = target_dir
        .join(WASM_TARGET)
        .join("release")
        .join("nu-sandbox.wasm");
    std::fs::copy(&built, &dest)
        .unwrap_or_else(|e| panic!("could not copy {}: {e}", built.display()));
}
