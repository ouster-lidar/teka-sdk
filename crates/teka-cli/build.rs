use std::{env, process::Command};

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    let stdout = String::from_utf8(output.stdout).ok()?;
    output.status.success().then(|| stdout.trim().to_owned())
}

/// Short commit hash, suffixed with `-dirty` for uncommitted changes.
fn git_rev() -> Option<String> {
    // Skip an unrelated enclosing repository, such as a crates.io source
    // unpacked under a version-controlled home directory.
    if git(&["rev-parse", "--show-prefix"])? != "crates/teka-cli/" {
        return None;
    }
    println!("cargo:rerun-if-changed=.");
    for path in ["HEAD", "index", "refs", "packed-refs"] {
        let path = git(&["rev-parse", "--git-path", path])?;
        println!("cargo:rerun-if-changed={path}");
    }
    git(&[
        "describe",
        "--always",
        "--abbrev=7",
        "--dirty",
        "--exclude=*",
    ])
}

fn main() {
    println!("cargo:rerun-if-env-changed=TEKA_GIT_REV");
    // Nix builds have no .git, so the flake passes the revision instead.
    let rev = env::var("TEKA_GIT_REV").ok().filter(|rev| !rev.is_empty());
    let version = env!("CARGO_PKG_VERSION");
    let version = match rev.or_else(git_rev) {
        Some(rev) => format!("{version} ({rev})"),
        None => version.to_owned(),
    };
    println!("cargo:rustc-env=TEKA_VERSION={version}");
}
