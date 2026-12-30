use std::path::PathBuf;

use sha2::{Digest, Sha256};

fn main() {
    let manifest_dir =
        PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set"));

    let candidates = [
        ("../../Cargo.lock", manifest_dir.join("../../Cargo.lock")),
        ("Cargo.lock", manifest_dir.join("Cargo.lock")),
        ("Cargo.toml", manifest_dir.join("Cargo.toml")),
    ];

    let (label, bytes) = candidates
        .iter()
        .find_map(|(label, path)| std::fs::read(path).ok().map(|data| (*label, data)))
        .expect("at least one lockfile or manifest must be readable");

    println!("cargo:rerun-if-changed={label}");
    let digest = format!("{:x}", Sha256::digest(&bytes));
    println!("cargo:rustc-env=ACTEON_CARGO_LOCK_SHA256={digest}");
}
