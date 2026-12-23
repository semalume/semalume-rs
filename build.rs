use std::env;
use std::process::Command;

fn parse_version(text: &str) -> Option<[u64; 3]> {
    let mut parts = text.trim().trim_start_matches('v').split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some([major, minor, patch])
}

fn git_version() -> Option<[u64; 3]> {
    let manifest = env::var("CARGO_MANIFEST_DIR").ok()?;
    let output = Command::new("git")
        .args([
            "-C",
            &manifest,
            "describe",
            "--tags",
            "--match",
            "v[0-9]*",
            "--abbrev=0",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let tag = String::from_utf8(output.stdout).ok()?;
    parse_version(tag.trim())
}

fn main() {
    println!("cargo:rerun-if-env-changed=SEMALUME_VERSION");
    println!("cargo:rerun-if-changed=.git/HEAD");
    println!("cargo:rerun-if-changed=.git/refs/tags");

    let package_version = env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let version = env::var("SEMALUME_VERSION")
        .ok()
        .filter(|value| !value.is_empty())
        .or_else(|| {
            let pkg = parse_version(&package_version)?;
            let tag = git_version()?;
            Some(if pkg >= tag { package_version.clone() } else { format!("{}.{}.{}", tag[0], tag[1], tag[2]) })
        })
        .unwrap_or(package_version);
    println!("cargo:rustc-env=SEMALUME_VERSION={version}");
}
