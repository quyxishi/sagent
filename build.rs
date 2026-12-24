use std::{
    env,
    process::{Command, Output},
};

fn main() {
    let rustc_output: Output = Command::new("rustc")
        .arg("--version")
        .output()
        .expect("Failed to execute rustc");

    // *

    println!(
        "cargo:rustc-env=CARGO_PKG_PROFILE={}",
        env::var("PROFILE").unwrap()
    );
    println!(
        "cargo:rustc-env=CARGO_PKG_RUSTC_VERSION={}",
        String::from_utf8_lossy(&rustc_output.stdout)
    );
}
