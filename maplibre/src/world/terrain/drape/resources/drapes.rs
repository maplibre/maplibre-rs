//! Allocation and deferred content of terrain drape textures.
//!
//! A drape belongs to a terrain tile of one view. Each view selects the source tiles of a
//! drape from its own covering, so two views draping the same terrain tile want different
//! content in it; with one texture between them each would find the other's content changed
//! and draw it again every frame, and what a view shows would depend on which other views
//! share its frame. The lookups by tile answer for the view chosen with
//! [`TerrainResources::show_drapes_of`], and the spare textures are common to all.
use rustc_hash::FxHashSet as HashSet;

use super::TerrainResources;
use crate::{
    coords::WorldTileCoords,
    render::{eye_covering::ViewSlotId, resource::Texture},
    terrain::drape_cache::DrapeState,
};

/// A view, `None` for a map drawn without view slots, and a terrain tile it drapes.
pub(crate) type DrapeKey = (Option<ViewSlotId>, WorldTileCoords);

/// A drape texture with the view of its first level, which the drape pass draws into every
/// time the drape is redrawn; the texture's own view spans every level, which an attachment
/// may not.
pub(crate) struct DrapeTexture {
    id: u64,
    top_level: wgpu::TextureView,
    texture: Texture,
}

impl DrapeTexture {
    fn new(texture: Texture) -> Self {
        let top_level = texture.as_ref().create_view(&wgpu::TextureViewDescriptor {
            label: Some("drape top level"),
            base_mip_level: 0,
            mip_level_count: Some(1),
            ..Default::default()
        });
        Self {
            id: super::next_texture_id(),
            top_level,
            texture,
        }
    }

    #[inline]
    fn extent_px(&self) -> u32 {
        self.texture.extent().width
    }

    #[inline]
    fn gpu_bytes(&self) -> usize {
        (self.extent_px() as usize).pow(2) * 4 * 4 / 3
    }
}

/// Caps drape mip chain depth to the levels terrain sampling actually needs (`64×64` floor),
/// cutting per-drape render-pass count down to `3–6`.
fn drape_mip_levels(size: u32) -> u32 {
    if size >= 2048 {
        6
    } else if size >= 1024 {
        5
    } else if size >= 512 {
        4
    } else {
        3
    }
}

fn create_drape_texture(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    size: u32,
) -> DrapeTexture {
    DrapeTexture::new(Texture::new_mipmapped_capped(
        Some("drape texture"),
        device,
        format,
        size,
        size,
        drape_mip_levels(size),
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
    ))
}

/// Selects the tiered drape texture edge resolution by camera-distance rank, pitch, and
/// memory pressure:
/// - Under `Comfortable`: when not steeply pitched, foreground focus tiles (`rank < 8`) get
///   full `drape_size`; under steep pitch (`>= 25°`), foreground caps at `<= 1024`;
///   mid-range (`8..18`) get `<= 1024`, outer (`18..36`) get `<= 512`, far horizon (`>= 36`)
///   get `<= 256`, and ahead-of-view prefetch gets `<= 512`.
/// - Under `tight_memory` (`Low | Critical`): steps down each band cleanly.
pub(super) fn tier_drape_size_for(
    drape_size: u32,
    rank: usize,
    (prefetch, tight_memory, steep_pitch): (bool, bool, bool),
) -> u32 {
    if drape_size == 0 {
        return 0;
    }
    if tight_memory {
        if prefetch || rank >= 14 {
            drape_size.min(super::MIN_DRAPE_SIZE)
        } else if rank >= 4 {
            drape_size.min(512)
        } else {
            drape_size.min(1024)
        }
    } else if prefetch {
        drape_size.min(512)
    } else if rank >= 36 {
        drape_size.min(super::MIN_DRAPE_SIZE)
    } else if rank >= 18 {
        drape_size.min(512)
    } else if steep_pitch || rank >= 8 {
        drape_size.min(1024)
    } else {
        drape_size
    }
}

impl TerrainResources {
    /// Chooses the view whose drapes tile lookups answer with and synchronizes active drape mode.
    pub(crate) fn sync_frame_drape_mode(
        &mut self,
        device: &wgpu::Device,
        view: Option<ViewSlotId>,
        mode: crate::render::settings::TerrainDrapeMode,
    ) {
        self.drape_view = view;
        if self.drape_mode != mode {
            self.set_drape_mode(device, mode);
        }
    }

    /// Releases the drapes of a view that draws no more; their textures become spare.
    #[cfg(feature = "headless")]
    pub(crate) fn release_drapes_of(&mut self, view: Option<ViewSlotId>) {
        self.drapes.retain(|(owner, _)| *owner != view);
        self.drape_retain_state.remove(&view);
    }

    fn drape_key(&self, coords: WorldTileCoords) -> DrapeKey {
        (self.drape_view, coords)
    }

    fn tier_drape_size(
        &self,
        rank: usize,
        prefetch: bool,
        tight_memory: bool,
        steep_pitch: bool,
    ) -> u32 {
        tier_drape_size_for(self.drape_size, rank, (prefetch, tight_memory, steep_pitch))
    }

    /// Gives a view tile a drape texture at full `self.drape_size` and reports what it holds.
    pub fn acquire_drape(
        &mut self,
        device: &wgpu::Device,
        coords: WorldTileCoords,
        fingerprint: u64,
        may_create: bool,
    ) -> DrapeState {
        self.acquire_drape_ranked(device, coords, 0, fingerprint, may_create)
    }

    /// Gives a view tile a distance-LOD tiered drape texture according to its nearest-first `rank`.
    pub fn acquire_drape_ranked(
        &mut self,
        device: &wgpu::Device,
        coords: WorldTileCoords,
        rank: usize,
        fingerprint: u64,
        may_create: bool,
    ) -> DrapeState {
        self.acquire_drape_ranked_with_pressure(
            device,
            coords,
            rank,
            fingerprint,
            may_create,
            false,
        )
    }

    /// Pressure-aware variant of [`acquire_drape_ranked`](Self::acquire_drape_ranked).
    pub fn acquire_drape_ranked_with_pressure(
        &mut self,
        device: &wgpu::Device,
        coords: WorldTileCoords,
        rank: usize,
        fingerprint: u64,
        may_create: bool,
        tight_memory: bool,
    ) -> DrapeState {
        self.acquire_drape_ranked_for_view(
            device,
            coords,
            rank,
            fingerprint,
            may_create,
            (tight_memory, false),
        )
    }

    /// Distance-, pressure-, and pitch-aware variant of [`acquire_drape_ranked`].
    pub(crate) fn acquire_drape_ranked_for_view(
        &mut self,
        device: &wgpu::Device,
        coords: WorldTileCoords,
        rank: usize,
        fingerprint: u64,
        may_create: bool,
        (tight_memory, steep_pitch): (bool, bool),
    ) -> DrapeState {
        let format = self.color_format;
        let size = self.tier_drape_size(rank, false, tight_memory, steep_pitch);
        let key = self.drape_key(coords);
        self.drapes.acquire_matching(
            key,
            fingerprint,
            may_create,
            |drape| drape.extent_px() >= size,
            |drape| drape.extent_px() == size,
            || create_drape_texture(device, format, size),
        )
    }

    /// Like [`acquire_drape`](Self::acquire_drape), for a drape prepared ahead of the view.
    pub fn acquire_ahead_drape(
        &mut self,
        device: &wgpu::Device,
        coords: WorldTileCoords,
        fingerprint: u64,
        may_create: bool,
    ) -> DrapeState {
        self.acquire_ahead_drape_with_pressure(device, coords, fingerprint, may_create, false)
    }

    /// Pressure-aware variant of [`acquire_ahead_drape`](Self::acquire_ahead_drape).
    pub fn acquire_ahead_drape_with_pressure(
        &mut self,
        device: &wgpu::Device,
        coords: WorldTileCoords,
        fingerprint: u64,
        may_create: bool,
        tight_memory: bool,
    ) -> DrapeState {
        let format = self.color_format;
        let size = self.tier_drape_size(usize::MAX, true, tight_memory, false);
        let key = self.drape_key(coords);
        self.drapes.acquire_ahead_matching(
            key,
            fingerprint,
            may_create,
            |drape| drape.extent_px() >= size,
            |drape| drape.extent_px() == size,
            || create_drape_texture(device, format, size),
        )
    }

    /// Whether the active view already holds a valid drape for `coords` whose fingerprint and
    /// tiered edge size satisfy the current frame without redrawing.
    pub(crate) fn holds_matching_drape(
        &self,
        coords: WorldTileCoords,
        rank: usize,
        fingerprint: u64,
        (prefetch, tight_memory, steep_pitch): (bool, bool, bool),
    ) -> bool {
        let size = self.tier_drape_size(rank, prefetch, tight_memory, steep_pitch);
        self.drapes
            .matches(self.drape_key(coords), fingerprint, |drape| {
                drape.extent_px() >= size
            })
    }

    /// Whether the active view already holds a drape slot (drawn or undrawn) for `coords`.
    pub(crate) fn holds_drape(&self, coords: WorldTileCoords) -> bool {
        self.drapes.holds(self.drape_key(coords))
    }

    /// Number of active drape slots currently held by the active view.
    pub(crate) fn view_drape_count(&self) -> usize {
        let view = self.drape_view;
        self.drapes.count(|(owner, _)| *owner == view)
    }

    fn drape_retain_matches(
        &self,
        view: Option<ViewSlotId>,
        target_coords: &[WorldTileCoords],
        view_textures: usize,
    ) -> bool {
        self.drape_retain_state
            .get(&view)
            .is_some_and(|(prev_targets, prev_allowance, clean)| {
                *clean
                    && *prev_allowance == view_textures
                    && crate::terrain::coverage::same_tile_set(
                        prev_targets.as_slice(),
                        target_coords,
                    )
            })
    }

    /// Returns whether the previous frame's retain state matches `(target_coords, view_textures)`
    /// cleanly (zero unready/new/deferred tiles); otherwise computes `keep` and calls `retain_drapes`.
    pub(crate) fn retain_drapes_if_stale(
        &mut self,
        target_coords: &[WorldTileCoords],
        view_textures: usize,
        compute_keep: impl FnOnce(&Self) -> HashSet<WorldTileCoords>,
    ) {
        if self.drape_retain_matches(self.drape_view, target_coords, view_textures) {
            return;
        }
        let keep = compute_keep(self);
        self.retain_drapes(&keep);
    }

    /// Records whether every acquired drape for the active view is ready and resident with no new
    /// or deferred redraws, allowing identical subsequent frames to skip `retain_drapes`.
    pub(crate) fn finish_drape_retain_state(
        &mut self,
        target_coords: &[WorldTileCoords],
        view_textures: usize,
        clean: bool,
    ) {
        let view = self.drape_view;
        if !clean {
            self.drape_retain_state.remove(&view);
            return;
        }
        let entry = self
            .drape_retain_state
            .entry(view)
            .or_insert_with(|| (Vec::new(), 0, false));
        if !crate::terrain::coverage::same_tile_set(entry.0.as_slice(), target_coords) {
            entry.0.clear();
            entry.0.extend_from_slice(target_coords);
        }
        entry.1 = view_textures;
        entry.2 = true;
    }

    /// Leaves a drape acquired this frame undrawn, to be drawn on the next.
    pub fn defer_drape(&mut self, coords: WorldTileCoords, state: DrapeState) {
        let key = self.drape_key(coords);
        self.drapes.defer(key, state);
    }

    /// Drape textures held, parked and spare together.
    pub fn drape_texture_total(&self) -> usize {
        self.drapes.total_textures()
    }

    /// Drops the parked and spare drape textures.
    pub fn shed_spare_drapes(&mut self) {
        self.drapes.shed_spares();
    }

    /// Fills the mip levels of a drape texture after its layers were drawn into it.
    pub fn generate_drape_mipmaps(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        texture: &Texture,
    ) {
        if let Some(mipmaps) = &self.mipmaps {
            mipmaps.generate(device, encoder, texture.as_ref());
        }
    }

    /// Keeps the requested tile drapes of the view active and parks its other textures with
    /// their content; the drapes of other views stay as they are. Older parked textures are
    /// recycled or dropped according to the cache's spare limits.
    fn retain_drapes(&mut self, keep: &HashSet<WorldTileCoords>) {
        let view = self.drape_view;
        self.drapes
            .retain(|(owner, coords)| *owner != view || keep.contains(coords));
    }

    /// Whether a view has drawn the tile's drape, in use or parked after it left the view.
    pub fn holds_shown_drape(&self, coords: WorldTileCoords) -> bool {
        self.drapes.holds_shown(self.drape_key(coords))
    }

    /// Drape texture of a view tile.
    pub fn drape_texture(&self, coords: WorldTileCoords) -> Option<&Texture> {
        self.drapes
            .get(self.drape_key(coords))
            .map(|drape| &drape.texture)
    }

    pub(crate) fn drape_id(&self, coords: WorldTileCoords) -> Option<u64> {
        self.drapes
            .get(self.drape_key(coords))
            .map(|drape| drape.id)
    }

    /// Edge resolution in pixels of the resident drape texture assigned to `coords`, if any.
    pub fn drape_edge_px(&self, coords: WorldTileCoords) -> Option<u32> {
        self.drapes
            .get(self.drape_key(coords))
            .map(DrapeTexture::extent_px)
    }

    /// Total GPU bytes held by all active, parked, and free mipmapped drape textures.
    pub(super) fn drape_texture_bytes(&self) -> usize {
        self.drapes
            .iter_all_textures()
            .map(DrapeTexture::gpu_bytes)
            .sum()
    }

    /// Drape texture of a view tile with the view of its first level, the one drawn into.
    pub(crate) fn drape_target(
        &self,
        coords: WorldTileCoords,
    ) -> Option<(&Texture, &wgpu::TextureView)> {
        self.drapes
            .get(self.drape_key(coords))
            .map(|drape| (&drape.texture, &drape.top_level))
    }

    /// Drape textures held for tiles, and parked or waiting in the free list.
    pub fn drape_counts(&self) -> (usize, usize) {
        (
            self.drapes.len(),
            self.drapes.parked_len() + self.drapes.free_len(),
        )
    }
}
