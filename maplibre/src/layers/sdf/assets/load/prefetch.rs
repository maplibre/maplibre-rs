//! Concurrent startup prefetch for `HTTPS` sprite sheets and `0-255` Latin glyph ranges.

use super::sprite_sources;
#[cfg(any(
    target_arch = "wasm32",
    all(feature = "native-io", feature = "thread-safe-futures")
))]
use super::{fetch_sprite_sheet, glyph_range};
use crate::{
    io::source_client::{HttpClient, SourceClient},
    style::{layer::LayerPaint, Style},
};

pub(crate) struct PrefetchPlan {
    has_symbols: bool,
    #[cfg(any(
        target_arch = "wasm32",
        all(feature = "native-io", feature = "thread-safe-futures")
    ))]
    pixel_ratio: f32,
    sources: Vec<(String, String)>,
    stacks: Vec<String>,
    #[cfg_attr(
        not(any(
            target_arch = "wasm32",
            all(feature = "native-io", feature = "thread-safe-futures")
        )),
        allow(dead_code)
    )]
    glyph_template: Option<String>,
}

impl PrefetchPlan {
    pub(crate) fn from_style(style: &Style, pixel_ratio: f32) -> Self {
        let mut stacks = Vec::new();
        let mut has_symbols = false;
        for layer in &style.layers {
            if layer.type_ == "symbol" && !layer.is_hidden() {
                has_symbols = true;
                if let Some(LayerPaint::Symbol(paint)) = &layer.paint {
                    if paint.text_field.is_some() && paint.properties.contains_key("text-font") {
                        let stack = paint.font_stack();
                        if !stack.is_empty() && !stacks.contains(&stack) && stacks.len() < 4 {
                            stacks.push(stack);
                        }
                    }
                }
            }
        }
        let sources: Vec<_> = if has_symbols {
            sprite_sources(style.sprite.as_ref())
                .into_iter()
                .filter(|(_, url)| url.starts_with("https://"))
                .collect()
        } else {
            Vec::new()
        };
        let glyph_template = has_symbols
            .then_some(style.glyphs.as_deref())
            .flatten()
            .filter(|url| url.starts_with("https://"))
            .map(str::to_owned);
        #[cfg(not(any(
            target_arch = "wasm32",
            all(feature = "native-io", feature = "thread-safe-futures")
        )))]
        let _ = pixel_ratio;
        Self {
            has_symbols,
            #[cfg(any(
                target_arch = "wasm32",
                all(feature = "native-io", feature = "thread-safe-futures")
            ))]
            pixel_ratio,
            sources,
            stacks,
            glyph_template,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        !self.has_symbols || (self.sources.is_empty() && self.stacks.is_empty())
    }

    #[cfg(all(
        not(target_arch = "wasm32"),
        feature = "native-io",
        feature = "thread-safe-futures"
    ))]
    async fn execute_decoded<HC: HttpClient>(self, client: &SourceClient<HC>) {
        if self.is_empty() {
            return;
        }
        let tpl = self.glyph_template.as_deref();
        let pixel_ratio = self.pixel_ratio;
        let sprite_fut = futures::future::join_all(
            self.sources
                .iter()
                .map(|(prefix, url)| fetch_sprite_sheet(client, prefix, url, pixel_ratio)),
        );
        let glyph_fut = futures::future::join_all(tpl.into_iter().flat_map(|t| {
            self.stacks
                .iter()
                .map(move |stack| glyph_range(client, Some(t), stack, 0))
        }));
        let _ = futures::future::join(sprite_fut, glyph_fut).await;
    }

    /// Pre-fetches and decodes sprites and `0-255` glyph ranges into `client`'s `AssetCache`.
    #[cfg(target_arch = "wasm32")]
    pub(crate) async fn execute_decoded_wasm<HC: HttpClient>(self, client: &SourceClient<HC>) {
        if self.is_empty() {
            return;
        }
        let tpl = self.glyph_template.as_deref();
        let pixel_ratio = self.pixel_ratio;
        let sprite_fut = async {
            let _ = crate::util::async_join::join_all_concurrent(
                self.sources
                    .iter()
                    .map(|(prefix, url)| fetch_sprite_sheet(client, prefix, url, pixel_ratio)),
            )
            .await;
            Ok::<(), ()>(())
        };
        let glyph_fut = async {
            if let Some(tpl) = tpl {
                let _ = crate::util::async_join::join_all_concurrent(
                    self.stacks
                        .iter()
                        .map(|stack| glyph_range(client, Some(tpl), stack, 0)),
                )
                .await;
            }
            Ok::<(), ()>(())
        };
        if crate::util::async_join::try_join2(sprite_fut, glyph_fut)
            .await
            .is_err()
        {}
    }
}

/// Pre-fetches and decodes `HTTPS` sprites and `0-255` glyph ranges into a tile worker's cache.
pub fn spawn_worker_symbol_prefetch<HC: HttpClient + 'static>(
    client: SourceClient<HC>,
    style: &Style,
    pixel_ratio: f32,
) {
    let plan = PrefetchPlan::from_style(style, pixel_ratio);
    if plan.is_empty() {
        return;
    }
    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_futures::spawn_local(async move {
        plan.execute_decoded_wasm(&client).await;
    });
    #[cfg(not(target_arch = "wasm32"))]
    let _ = (client, plan);
}

/// Fires `HTTPS` sprite and `0-255` glyph prefetch in the background without blocking map
/// initialization on remote asset latency.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn spawn_style_symbol_prefetch<HC: HttpClient>(
    client: SourceClient<HC>,
    style: &Style,
    pixel_ratio: f32,
) {
    let plan = PrefetchPlan::from_style(style, pixel_ratio);
    if plan.is_empty() {
        return;
    }
    #[cfg(all(feature = "native-io", feature = "thread-safe-futures"))]
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            plan.execute_decoded(&client).await;
        });
    }
    #[cfg(not(all(feature = "native-io", feature = "thread-safe-futures")))]
    let _ = (client, plan);
}
