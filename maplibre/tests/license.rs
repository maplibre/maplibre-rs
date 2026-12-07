//! Every crate and package declares the license expression the repository's license files
//! back: MIT or Apache-2.0 for Rust crates and MIT for Web packages.

#![allow(clippy::expect_used)]

use std::{fs, path::Path};

const CRATE_LICENSE: &str = "MIT OR Apache-2.0";
const PACKAGE_LICENSE: &str = "MIT";

fn read(path: &str) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    fs::read_to_string(root.join(path)).expect(path)
}

/// The value of the manifest's `license = "…"` line, if it has one.
fn cargo_license(manifest: &str) -> Option<String> {
    manifest.lines().find_map(|line| {
        let value = line.trim().strip_prefix("license")?.trim_start();
        let value = value.strip_prefix('=')?.trim();
        Some(value.trim_matches('"').to_owned())
    })
}

#[test]
fn the_license_files_are_complete() {
    assert!(read("LICENSE-MIT").starts_with("MIT License"));
    assert!(read("LICENSE-APACHE").contains("Apache License"));
}

#[test]
fn every_crate_declares_the_licenses_of_its_code() {
    assert_eq!(env!("CARGO_PKG_LICENSE"), CRATE_LICENSE);
    let workspace = read("Cargo.toml");
    assert_eq!(cargo_license(&workspace).as_deref(), Some(CRATE_LICENSE));
    let members = workspace
        .split_once("members = [")
        .and_then(|(_, rest)| rest.split_once(']'))
        .expect("workspace members")
        .0;
    for member in members
        .split(',')
        .map(|member| member.trim().trim_matches('"'))
    {
        if member.is_empty() {
            continue;
        }
        let manifest = read(&format!("{member}/Cargo.toml"));
        assert!(
            manifest.contains("license.workspace = true"),
            "{member} inherits the workspace license"
        );
    }
}

#[test]
fn every_package_declares_the_licenses_of_its_code() {
    for (package, license) in [("web/lib", PACKAGE_LICENSE), ("web/demo", PACKAGE_LICENSE)] {
        for file in ["package.json", "package-lock.json"] {
            let path = format!("{package}/{file}");
            let json: serde_json::Value = serde_json::from_str(&read(&path)).expect(&path);
            let declared = if file == "package.json" {
                json.get("license").unwrap_or(&serde_json::Value::Null)
            } else {
                json.get("packages")
                    .and_then(|packages| packages.get(""))
                    .and_then(|root| root.get("license"))
                    .unwrap_or(&serde_json::Value::Null)
            };
            assert_eq!(declared, license, "{path}");
        }
    }
}
