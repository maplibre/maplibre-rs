//! Ingests worker-built 3D landmark mesh buckets into tile entities.

use std::{borrow::Cow, marker::PhantomData, rc::Rc};

use crate::{
    context::MapContext,
    environment::Environment,
    io::{
        apc::{apply_worker_messages, AsyncProcedureCall},
        tile_retry::{self, RequestKind},
    },
    kernel::Kernel,
    mesh::{MeshLayerBucketComponent, MeshLayerTessellated, MeshTransferables},
    schedule::system::{System, SystemResult},
};

pub(crate) struct PopulateWorldSystem<E: Environment, T> {
    kernel: Rc<Kernel<E>>,
    phantom_t: PhantomData<T>,
}

impl<E: Environment, T> PopulateWorldSystem<E, T> {
    pub(crate) fn new(kernel: &Rc<Kernel<E>>) -> Self {
        Self {
            kernel: kernel.clone(),
            phantom_t: PhantomData,
        }
    }
}

impl<E: Environment, T: MeshTransferables> System for PopulateWorldSystem<E, T> {
    fn name(&self) -> Cow<'static, str> {
        "mesh_populate_world_system".into()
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
        let mut messages = self
            .kernel
            .apc()
            .receive(|message| message.has_tag(T::MeshLayerTessellated::message_tag()))
            .peekable();
        if messages.peek().is_none() || renderer.settings.buffer_pools.is_empty() {
            return Ok(());
        }
        let layer_by_id = style.cached_layer_index_by_id();
        let mut handled = false;
        apply_worker_messages(messages, |message| {
            let attempt = message.attempt();
            let payload = message.into_transferable::<T::MeshLayerTessellated>()?;
            let coords = payload.coords();
            if !tile_retry::accepts(world, coords, RequestKind::Vector, attempt) {
                return Ok(());
            }
            if !layer_by_id.contains_key(payload.style_layer_id()) {
                return Ok(());
            }
            let bucket = payload.to_bucket();
            if let Some(component) = world
                .tiles
                .query_mut::<&mut MeshLayerBucketComponent>(coords)
            {
                component.ingest_bucket(bucket);
            } else if let Some(mut entity) = world.tiles.spawn_mut(coords) {
                entity.insert(MeshLayerBucketComponent {
                    layers: vec![bucket],
                    pending_replacements: Vec::new(),
                    uploaded_stamp: None,
                    dem_epoch: 0,
                    evicted_after_release: false,
                });
            } else {
                return Ok(());
            }
            handled = true;
            Ok(())
        })?;
        if handled {
            crate::tcs::tile_epochs::bump_mesh_arrival_epoch(world);
        }
        Ok(())
    }
}
