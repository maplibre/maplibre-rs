//! Glyphs and sprites for fixtures, read from the harness assets instead of a server.

use std::{path::PathBuf, sync::Arc};

use maplibre::{
    io::source_client::{HttpClient, HttpSourceClient, SourceClient, SourceFetchError},
    sdf::assets::{load_symbol_assets, SymbolAssetConfig, SymbolAtlas},
    style::{layer::StyleLayer, Style},
};

/// Serves `local://glyphs/...` and `local://sprites/...` from `render-tests/src/assets`.
#[derive(Clone)]
struct LocalAssets;

fn asset_path(url: &str) -> Option<PathBuf> {
    let relative = url.strip_prefix("local://")?;
    let (directory, rest) = relative.split_once('/')?;
    if !matches!(directory, "glyphs" | "sprites" | "fonts") {
        return None;
    }
    Some(
        PathBuf::from("render-tests/src/assets")
            .join(directory)
            .join(percent_decoded(rest)),
    )
}

fn percent_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        let escape = (byte == b'%')
            .then(|| bytes.get(index + 1..index + 3))
            .flatten()
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match escape {
            Some(escaped) => {
                decoded.push(escaped);
                index += 3;
            }
            None => {
                decoded.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

#[async_trait::async_trait]
impl HttpClient for LocalAssets {
    async fn fetch(&self, url: &str) -> Result<Vec<u8>, SourceFetchError> {
        let missing = || SourceFetchError::not_found(url);
        let path = asset_path(url).ok_or_else(missing)?;
        std::fs::read(path).map_err(|_| missing())
    }
}

/// The atlas of the glyphs and sprites the symbols of `layers`, one source's layers as its tile
/// is cut, use in `tile`. The loader is asynchronous but every read is a local file, so it is
/// driven to completion here.
pub(crate) fn load_atlas_blocking(
    style: &Style,
    layers: &[StyleLayer],
    tile: &[u8],
    (zoom, pixel_ratio): (f64, f64),
) -> Result<Option<Arc<SymbolAtlas>>, String> {
    let client = SourceClient::new(HttpSourceClient::new(LocalAssets));
    let mut config = SymbolAssetConfig::of(style);
    config.pixel_ratio = pixel_ratio as f32;
    let atlas = tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current()
            .block_on(load_symbol_assets(&client, config, layers, tile, zoom))
    })
    .map_err(|error| format!("Cannot load symbol assets: {error:?}"))?;
    Ok(Some(atlas))
}
