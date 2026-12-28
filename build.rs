//! Collects what `chabeau --version` says about the build.
//!
//! Package maintainers can set `SOURCE_DATE_EPOCH` to choose the build time, or
//! `VERGEN_IDEMPOTENT` to leave out everything that differs between builds of the same
//! source. Without Git or a repository, the details about the commit are missing.

use std::env;
use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");
    println!("cargo:rerun-if-env-changed=VERGEN_IDEMPOTENT");

    set("TARGET", env::var("TARGET").ok());
    set("RUSTC", rustc_version());
    if env::var_os("VERGEN_IDEMPOTENT").is_some() {
        return;
    }
    set("TIME", Some(build_time().to_string()));
    // Git also looks in the folders above, which may belong to another project.
    if Path::new(".git").exists() {
        set("COMMIT", git(&["rev-parse", "HEAD"]));
        set("BRANCH", git(&["rev-parse", "--abbrev-ref", "HEAD"]));
        set(
            "DESCRIBE",
            git(&["describe", "--always", "--tags", "--dirty"]),
        );
        // The log of HEAD changes with every commit and checkout.
        for file in ["HEAD", "logs/HEAD"] {
            let path = git(&["rev-parse", "--git-path", file]);
            // Cargo would run this every time for a file that doesn't exist.
            if let Some(path) = path.filter(|path| Path::new(path).exists()) {
                println!("cargo:rerun-if-changed={path}");
            }
        }
    }
}

fn set(name: &str, value: Option<String>) {
    if let Some(value) = value {
        println!("cargo:rustc-env=CHABEAU_BUILD_{name}={value}");
    }
}

/// Seconds since 1970.
fn build_time() -> u64 {
    match env::var("SOURCE_DATE_EPOCH") {
        Ok(time) => time
            .trim()
            .parse()
            .expect("SOURCE_DATE_EPOCH must be a number of seconds"),
        Err(_) => SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |time| time.as_secs()),
    }
}

fn rustc_version() -> Option<String> {
    let details = output(Command::new(env::var_os("RUSTC")?).arg("-vV"))?;
    let mut lines = details.lines();
    lines
        .find_map(|line| line.strip_prefix("release: "))
        .map(str::to_string)
}

fn git(args: &[&str]) -> Option<String> {
    output(Command::new("git").arg("--no-optional-locks").args(args))
}

fn output(command: &mut Command) -> Option<String> {
    let output = command.output().ok().filter(|it| it.status.success())?;
    let text = String::from_utf8(output.stdout).ok()?;
    Some(text.trim().to_string()).filter(|text| !text.is_empty())
}
