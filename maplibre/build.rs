//! Validates shaders, generates protobuf and style-spec v8 bindings, and embeds static tiles.
use std::{
    env, fs,
    io::{self, Write},
    path::PathBuf,
};

use maplibre_build_tools::wgsl::validate_project_wgsl_blocking;

mod build_style_spec;
mod build_wgsl;

type BuildResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

#[cfg(all(feature = "embed-static-tiles", not(target_arch = "wasm32")))]
fn embed_tiles_statically_blocking() -> BuildResult {
    use std::path::Path;

    use maplibre_build_tools::mbtiles::extract_blocking;

    const MUNICH_X: u32 = 17425;
    const MUNICH_Y: u32 = 11365;
    const MUNICH_Z: u8 = 15;
    let out = Path::new(&env::var("OUT_DIR")?).join("extracted-tiles");
    if out.is_dir() {
        fs::remove_dir_all(&out)?;
    }
    let source = Path::new(&env::var("CARGO_MANIFEST_DIR")?)
        .join(format!("../test-data/munich-{MUNICH_Z}.mbtiles"));
    if source.exists() {
        writeln!(io::stdout().lock(), "cargo:rustc-cfg=static_tiles_found")?;
        extract_blocking(
            source,
            out,
            MUNICH_Z,
            (MUNICH_X - 2)..(MUNICH_X + 2),
            (MUNICH_Y - 2)..(MUNICH_Y + 2),
        )?;
    }
    Ok(())
}

fn generate_protobuf_blocking() -> BuildResult {
    let mut paths = Vec::new();
    for entry in fs::read_dir("./proto")? {
        let path = entry?.path();
        writeln!(
            io::stdout().lock(),
            "cargo:rerun-if-changed={}",
            path.display()
        )?;
        paths.push(path);
    }
    prost_build::compile_protos(&paths, &[PathBuf::from("./proto/")])?;
    Ok(())
}

fn main() -> BuildResult {
    writeln!(
        io::stdout().lock(),
        "cargo:rustc-check-cfg=cfg(static_tiles_found)"
    )?;
    writeln!(
        io::stdout().lock(),
        "cargo:rustc-check-cfg=cfg(web_sys_unstable_apis)"
    )?;
    validate_project_wgsl_blocking()?;
    #[cfg(all(feature = "embed-static-tiles", not(target_arch = "wasm32")))]
    embed_tiles_statically_blocking()?;
    generate_protobuf_blocking()?;
    build_wgsl::generate_minified_wgsl_blocking()?;
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?);
    build_style_spec::generate_style_spec_blocking(&manifest_dir)
}
