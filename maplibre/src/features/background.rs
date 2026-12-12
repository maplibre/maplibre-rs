//! Background paint, sky and atmosphere drawing for flat and globe views.

#![deny(missing_docs)]

use crate::{environment::Environment, plugin::Plugin};

pub mod altitude;
pub mod buffers;
pub mod globe_sky;
pub(crate) mod pattern;
pub mod queue_system;
pub mod render_commands;
pub mod resource_system;
pub(crate) mod visibility;

/// Registers background GPU resources and queue systems after the render stages exist.
/// The render plugin must be built before this plugin.
pub struct BackgroundPlugin;

impl Default for BackgroundPlugin {
    fn default() -> Self {
        Self
    }
}

impl<E: Environment> Plugin<E> for BackgroundPlugin {
    fn build(
        &self,
        schedule: &mut crate::schedule::Schedule,
        _kernel: std::rc::Rc<crate::kernel::Kernel<E>>,
        world: &mut crate::tcs::world::World,
        _renderer: &mut crate::render::Renderer,
    ) -> Result<(), crate::plugin::PluginError> {
        world.resources.insert(
            crate::render::eventually::Eventually::<
                crate::background::resource_system::BackgroundRenderPipeline,
            >::Uninitialized,
        );
        world.resources.insert(
            crate::render::eventually::Eventually::<
                crate::background::resource_system::GlobeBackgroundRenderPipeline,
            >::Uninitialized,
        );
        world.resources.insert(
            crate::render::eventually::Eventually::<
                crate::background::resource_system::AtmosphereRenderPipeline,
            >::Uninitialized,
        );
        world.resources.insert(
            crate::render::eventually::Eventually::<
                crate::background::resource_system::SkyRenderPipeline,
            >::Uninitialized,
        );
        world.resources.init::<buffers::BackgroundGpuBuffers>();
        crate::render::pass_refs::PassRefPopulators::register(
            world,
            crate::render::pass_refs::PassFrameRefs::DOMAIN_VECTOR,
            populate_background_pass_refs,
        );

        schedule.add_system_to_stage(
            crate::schedule::RenderStageLabel::Queue,
            queue_system::queue_system,
        )?;
        schedule.add_early_system_to_stage(
            crate::schedule::RenderStageLabel::PhaseSort,
            queue_system::flush_atmosphere_system,
        )?;
        schedule.add_system_to_stage(
            crate::schedule::RenderStageLabel::Prepare,
            crate::background::resource_system::resource_system,
        )?;
        Ok(())
    }
}

fn populate_background_pass_refs<'w>(
    world: &'w crate::tcs::world::World,
    refs: &mut crate::render::pass_refs::PassFrameRefs<'w>,
) {
    refs.set_slot(
        crate::render::pass_refs::DomainPassSlot::PatternResources,
        world
            .resources
            .get::<crate::vector::pattern::PatternResources>(),
    );
}
