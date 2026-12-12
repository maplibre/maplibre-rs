use std::{borrow::Cow, marker::PhantomData, rc::Rc};

use crate::{
    context::MapContext,
    environment::Environment,
    io::{
        apc::{apply_worker_messages, AsyncProcedureCall},
        tile_retry::{self, RequestKind},
    },
    kernel::Kernel,
    schedule::system::{System, SystemResult},
    sdf::SymbolTransferables,
};

pub struct PopulateWorldSystem<E: Environment, T> {
    kernel: Rc<Kernel<E>>,
    phantom_t: PhantomData<T>,
}

impl<E: Environment, T> PopulateWorldSystem<E, T> {
    pub fn new(kernel: &Rc<Kernel<E>>) -> Self {
        Self {
            kernel: kernel.clone(),
            phantom_t: Default::default(),
        }
    }
}

impl<E: Environment, T: SymbolTransferables> System for PopulateWorldSystem<E, T> {
    fn name(&self) -> Cow<'static, str> {
        "sdf_populate_world_system".into()
    }

    fn run(
        &mut self,
        MapContext {
            world,
            style,
            renderer,
            ..
        }: &mut MapContext,
    ) -> SystemResult {
        use super::upload_system::{replacements, wire::SymbolLayerTessellated};
        let mut messages = self
            .kernel
            .apc()
            .receive(|message| {
                message.has_tag(T::SymbolLayerTessellated::message_tag())
                    || message.has_tag(crate::sdf::provided::ProvidedImagesReport::message_tag())
            })
            .peekable();
        if messages.peek().is_none() || renderer.settings.symbol_pools.is_empty() {
            return Ok(());
        }
        let layer_by_id = style.cached_layer_index_by_id();
        let mut prop_interner = crate::tcs::property_interner::TilePropertyInterner::default();
        let mut state_memo = crate::style::feature_state::FeatureStateArcMemo::default();
        let mut handled = false;
        apply_worker_messages(messages, |message| {
            if message.has_tag(crate::sdf::provided::ProvidedImagesReport::message_tag()) {
                handled = true;
                let report =
                    message.into_transferable::<crate::sdf::provided::ProvidedImagesReport>()?;
                crate::sdf::provided::apply(world, *report);
            } else if message.has_tag(T::SymbolLayerTessellated::message_tag()) {
                let attempt = message.attempt();
                let message = message.into_transferable::<T::SymbolLayerTessellated>()?;
                let coords = message.coords();
                let mut bucket = message.to_bucket();
                if let Some(style_layer) =
                    tile_retry::accepts(world, coords, RequestKind::Vector, attempt)
                        .then(|| layer_by_id.get(bucket.style_layer_id.as_str()))
                        .flatten()
                        .and_then(|&idx| style.layers.get(idx))
                {
                    handled = true;
                    replacements::intern_symbol_bucket(
                        &mut prop_interner,
                        &world.tiles,
                        &mut bucket,
                    );
                    let retessellate = replacements::sync_arriving_symbol_bucket_for_layer(
                        style,
                        style_layer,
                        &mut bucket,
                        &mut state_memo,
                    );
                    let has_icons = bucket.atlas.as_ref().is_some_and(|atlas| atlas.has_icons());
                    replacements::accept_symbols(world, bucket);
                    if has_icons {
                        crate::sdf::provided::mark_sprite_icons(world, coords);
                    }
                    if retessellate {
                        tile_retry::refresh_tiles(world, RequestKind::Vector, &[coords]);
                    }
                }
            }
            Ok(())
        })?;
        if handled {
            crate::tcs::tile_epochs::bump_symbol_arrival_epoch(world);
        }

        Ok(())
    }
}
