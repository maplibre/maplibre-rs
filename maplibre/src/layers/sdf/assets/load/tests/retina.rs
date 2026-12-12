use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};

use super::*;
use crate::io::source_client::{HttpSourceClient, SourceFetchError};

#[derive(Clone)]
struct ScriptedSpriteServer {
    urls: Arc<Mutex<Vec<String>>>,
    png_1x: Vec<u8>,
    png_2x: Vec<u8>,
    has_2x: bool,
    fail_2x_transient: Arc<AtomicBool>,
}

#[cfg_attr(not(feature = "thread-safe-futures"), async_trait::async_trait(?Send))]
#[cfg_attr(feature = "thread-safe-futures", async_trait::async_trait)]
impl HttpClient for ScriptedSpriteServer {
    async fn fetch(&self, url: &str) -> Result<Vec<u8>, SourceFetchError> {
        self.urls.lock().expect("request list").push(url.into());
        if url.ends_with("0-255.pbf") {
            return Ok(include_bytes!("../../../../../../../data/0-255.pbf").to_vec());
        }
        if url.contains("@2x.") {
            if self.fail_2x_transient.load(Ordering::Relaxed) {
                return Err(SourceFetchError::temporary(std::io::Error::other(
                    "transient 2x failure",
                )));
            }
            if !self.has_2x {
                return Err(SourceFetchError::not_found(url));
            }
            if url.contains(".png") {
                return Ok(self.png_2x.clone());
            }
            if url.contains(".json") {
                return Ok(
                    br#"{"marker":{"x":0,"y":0,"width":4,"height":4,"pixelRatio":2}}"#.to_vec(),
                );
            }
        }
        if url.contains(".png") {
            return Ok(self.png_1x.clone());
        }
        if url.contains(".json") {
            return Ok(br#"{"marker":{"x":0,"y":0,"width":2,"height":2,"pixelRatio":1}}"#.to_vec());
        }
        Err(SourceFetchError::not_found(url))
    }
}

fn png_bytes(side: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(side, side, image::Rgba(rgba))
        .write_to(&mut png, image::ImageFormat::Png)
        .expect("PNG");
    png.into_inner()
}

fn sprite_style(sprite_url: &str) -> Style {
    serde_json::from_value(serde_json::json!({
        "version": 8,
        "sources": {},
        "glyphs": "https://fonts.invalid/{fontstack}/{range}.pbf",
        "sprite": sprite_url,
        "layers": [{
            "id": "poi",
            "type": "symbol",
            "source": "map",
            "source-layer": "places",
            "layout": {"icon-image": "marker"}
        }]
    }))
    .expect("style")
}

fn point_tile() -> Vec<u8> {
    geozero::mvt::Tile {
        layers: vec![geozero::mvt::tile::Layer {
            version: 2,
            name: "places".into(),
            features: vec![geozero::mvt::tile::Feature {
                r#type: Some(1),
                geometry: vec![9, 4096, 4096],
                ..Default::default()
            }],
            ..Default::default()
        }],
    }
    .encode_to_vec()
}

fn server(has_2x: bool) -> ScriptedSpriteServer {
    ScriptedSpriteServer {
        urls: Default::default(),
        png_1x: png_bytes(2, [255, 0, 0, 255]),
        png_2x: png_bytes(4, [0, 200, 255, 255]),
        has_2x,
        fail_2x_transient: Arc::new(AtomicBool::new(false)),
    }
}

#[tokio::test]
async fn retina_pixel_ratio_fetches_2x_sprite_with_query_and_skips_1x() {
    let srv = server(true);
    let client = SourceClient::new(HttpSourceClient::new(srv.clone()));
    let style = sprite_style("https://sprites.invalid/sprite?key=test");
    let config = SymbolAssetConfig {
        pixel_ratio: 2.0,
        ..SymbolAssetConfig::of(&style)
    };
    let atlas = load_symbol_assets(&client, config, &style.layers, &point_tile(), 12.0)
        .await
        .expect("retina sprite loads");
    let urls = srv.urls.lock().expect("urls");
    assert!(
        urls.iter()
            .any(|u| u == "https://sprites.invalid/sprite@2x.json?key=test"),
        "expected @2x json request: {urls:?}"
    );
    assert!(
        urls.iter()
            .any(|u| u == "https://sprites.invalid/sprite@2x.png?key=test"),
        "expected @2x png request: {urls:?}"
    );
    assert!(
        !urls
            .iter()
            .any(|u| u == "https://sprites.invalid/sprite.json?key=test"
                || u == "https://sprites.invalid/sprite.png?key=test"),
        "1x sprite must not be requested when @2x succeeds: {urls:?}"
    );
    let icon = atlas.icons.get("marker").expect("marker");
    assert_eq!((icon.rect[2], icon.rect[3]), (4, 4));
    assert_eq!(icon.metrics[3], 2.0);
}

#[tokio::test]
async fn retina_pixel_ratio_does_not_double_existing_2x_suffix() {
    let srv = server(true);
    let client = SourceClient::new(HttpSourceClient::new(srv.clone()));
    let style = sprite_style("https://sprites.invalid/emerald@2x");
    let config = SymbolAssetConfig {
        pixel_ratio: 2.0,
        ..SymbolAssetConfig::of(&style)
    };
    let atlas = load_symbol_assets(&client, config, &style.layers, &point_tile(), 12.0)
        .await
        .expect("explicit @2x sprite loads");
    let urls = srv.urls.lock().expect("urls");
    assert!(urls.contains(&"https://sprites.invalid/emerald@2x.json".to_owned()));
    assert!(urls.contains(&"https://sprites.invalid/emerald@2x.png".to_owned()));
    assert!(
        !urls.iter().any(|u| u.contains("@2x@2x")),
        "must not double @2x suffix: {urls:?}"
    );
    assert_eq!(atlas.icons.get("marker").expect("marker").metrics[3], 2.0);
}

#[tokio::test]
async fn retina_pixel_ratio_falls_back_to_1x_on_404_and_negative_caches_2x() {
    let srv = server(false);
    let client = SourceClient::new(HttpSourceClient::new(srv.clone()));
    let style = sprite_style("https://sprites.invalid/sprite");
    let config = SymbolAssetConfig {
        pixel_ratio: 2.0,
        ..SymbolAssetConfig::of(&style)
    };
    let atlas = load_symbol_assets(&client, config, &style.layers, &point_tile(), 12.0)
        .await
        .expect("falls back to 1x");
    let icon = atlas.icons.get("marker").expect("marker");
    assert_eq!((icon.rect[2], icon.rect[3]), (2, 2));
    assert_eq!(icon.metrics[3], 1.0);
    let first_count = srv.urls.lock().expect("urls").len();
    let _ = load_symbol_assets(&client, config, &style.layers, &point_tile(), 12.0)
        .await
        .expect("cached 1x hit");
    assert_eq!(
        srv.urls.lock().expect("urls").len(),
        first_count,
        "negative-cached @2x and cached 1x must issue zero extra HTTP requests"
    );
}

#[tokio::test]
async fn retina_pixel_ratio_propagates_retryable_error_without_degrading_to_1x() {
    let srv = server(true);
    srv.fail_2x_transient.store(true, Ordering::Relaxed);
    let client = SourceClient::new(HttpSourceClient::new(srv.clone()));
    let style = sprite_style("https://sprites.invalid/sprite");
    let config = SymbolAssetConfig {
        pixel_ratio: 2.0,
        ..SymbolAssetConfig::of(&style)
    };
    let err = load_symbol_assets(&client, config, &style.layers, &point_tile(), 12.0)
        .await
        .expect_err("transient @2x outage must propagate for retry");
    assert!(err.url.contains("@2x"), "unexpected error url: {}", err.url);
    assert!(
        !srv.urls
            .lock()
            .expect("urls")
            .iter()
            .any(|u| u.ends_with("/sprite.json") || u.ends_with("/sprite.png")),
        "transient @2x failure must not silently fall back to 1x"
    );
}

#[tokio::test]
async fn standard_pixel_ratio_fetches_1x_without_probing_2x() {
    let srv = server(true);
    let client = SourceClient::new(HttpSourceClient::new(srv.clone()));
    let style = sprite_style("https://sprites.invalid/sprite");
    let atlas = load_symbol_assets(
        &client,
        SymbolAssetConfig::of(&style),
        &style.layers,
        &point_tile(),
        12.0,
    )
    .await
    .expect("1x loads");
    let urls = srv.urls.lock().expect("urls");
    assert!(!urls.iter().any(|u| u.contains("@2x")), "{urls:?}");
    assert_eq!(atlas.icons.get("marker").expect("marker").metrics[3], 1.0);
}
