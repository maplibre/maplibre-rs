//! Ratchets wall-clock and sleep calls inside test code so time-dependent behavior uses held clocks.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

const CLOCK_TOKENS: [&str; 4] = [
    "Instant::now(",
    "SystemTime::now(",
    "thread::sleep(",
    "tokio::time::sleep(",
];

const CEILINGS: &[(&str, usize)] = &[
    ("maplibre/src/features/input/inertia/tests.rs", 4),
    ("maplibre/src/features/input/pan_handler/tests.rs", 1),
    ("maplibre/src/features/input/pinch_handler/tests.rs", 2),
    ("maplibre/src/features/input/tests.rs", 4),
    (
        "maplibre/src/features/input/zoom_handler/scroll/tests.rs",
        15,
    ),
    ("maplibre/src/features/input/zoom_handler/tests.rs", 3),
    ("maplibre/src/headless/map/state/signals/tests.rs", 4),
    (
        "maplibre/src/headless/map/suites/symbol_worker/provided/cost.rs",
        1,
    ),
    ("maplibre/src/headless/map/suites/tests/mesh_pixels.rs", 2),
    ("maplibre/src/headless/map/test_async.rs", 1),
    ("maplibre/tests/headless/empty_tile/helpers.rs", 1),
    ("maplibre/tests/headless/gpu_resource_lifecycle.rs", 5),
    ("render-tests/src/main.rs", 1),
];

fn collect_test_files(root: &Path, dir: &Path, is_src_tree: bool, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().and_then(|n| n.to_str()) == Some("expressions") {
                continue;
            }
            collect_test_files(root, &path, is_src_tree, out);
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let rel = path
            .strip_prefix(root)
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        if rel == "maplibre/tests/held_clock_ratchet.rs" {
            continue;
        }
        let is_test = !is_src_tree
            || rel.contains("/tests/")
            || rel.ends_with("/tests.rs")
            || rel.ends_with("_tests.rs")
            || rel.starts_with("maplibre/src/headless/");
        if is_test {
            out.push(path);
        }
    }
}

fn count_clock_tokens(contents: &str) -> usize {
    contents
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .map(|line| {
            CLOCK_TOKENS
                .iter()
                .map(|tok| line.matches(tok).count())
                .sum::<usize>()
        })
        .sum()
}

#[test]
fn test_code_does_not_add_wall_clock_or_sleep_calls() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir.parent().unwrap_or(manifest_dir);
    let ceilings: BTreeMap<&str, usize> = CEILINGS.iter().copied().collect();

    let mut files = Vec::new();
    collect_test_files(
        workspace_root,
        &workspace_root.join("maplibre/tests"),
        false,
        &mut files,
    );
    collect_test_files(
        workspace_root,
        &workspace_root.join("render-tests/src"),
        false,
        &mut files,
    );
    collect_test_files(
        workspace_root,
        &workspace_root.join("maplibre/src"),
        true,
        &mut files,
    );
    files.sort();

    let mut violations = Vec::new();
    for file in files {
        let rel = file
            .strip_prefix(workspace_root)
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let Ok(contents) = fs::read_to_string(&file) else {
            continue;
        };
        let count = count_clock_tokens(&contents);
        let limit = ceilings.get(rel.as_str()).copied().unwrap_or(0);
        if count > limit {
            violations.push(format!(
                "{rel}: found {count} wall-clock/sleep call(s), ceiling {limit} (drive time from FrameInput::advance instead)"
            ));
        }
    }
    assert!(
        violations.is_empty(),
        "wall-clock/sleep regression in test code:\n{}",
        violations.join("\n")
    );
}
