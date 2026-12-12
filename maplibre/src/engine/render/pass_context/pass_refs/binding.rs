//! Compact handle identities and cached render-pass binding helpers for `TrackedRenderPass`.

use std::hash::{Hash, Hasher};

use smallvec::SmallVec;

/// Compact handle identity captured from `wgpu` resource `Hash` implementations without cloning
/// underlying `JsValue` / `Arc` wrappers inside `TrackedRenderPass`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::engine::render) struct HandleId {
    first: u64,
    second: u64,
    tail: u64,
}

impl HandleId {
    #[inline]
    pub(in crate::engine::render) fn of<T: Hash + ?Sized>(value: &T) -> Self {
        let mut hasher = HandleIdHasher {
            count: 0,
            first: 0,
            second: 0,
            tail: 0,
        };
        value.hash(&mut hasher);
        Self {
            first: hasher.first,
            second: hasher.second,
            tail: hasher.tail,
        }
    }
}

struct HandleIdHasher {
    count: u8,
    first: u64,
    second: u64,
    tail: u64,
}

impl HandleIdHasher {
    #[inline]
    fn push(&mut self, value: u64) {
        match self.count {
            0 => {
                self.first = value;
                self.count = 1;
            }
            1 => {
                self.second = value;
                self.count = 2;
            }
            _ => {
                self.tail = self
                    .tail
                    .rotate_left(7)
                    .wrapping_add(value)
                    .wrapping_mul(0x9e37_79b9_7f4a_7c15);
            }
        }
    }
}

impl Hasher for HandleIdHasher {
    fn finish(&self) -> u64 {
        self.second ^ self.first.rotate_left(13) ^ self.tail
    }

    fn write(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            self.push(0);
            return;
        }
        let len_tag = (bytes.len() as u64).rotate_left(56);
        for (idx, chunk) in bytes.chunks(8).enumerate() {
            let mut word = 0_u64;
            for (i, &byte) in chunk.iter().enumerate() {
                word |= u64::from(byte) << (i * 8);
            }
            self.push(if idx == 0 { word ^ len_tag } else { word });
        }
    }

    fn write_u8(&mut self, i: u8) {
        self.push(u64::from(i));
    }

    fn write_u32(&mut self, i: u32) {
        self.push(u64::from(i));
    }

    fn write_u64(&mut self, i: u64) {
        self.push(i);
    }

    fn write_usize(&mut self, i: usize) {
        self.push(i as u64);
    }
}

/// A bound buffer range, compared by buffer identity, offset and size.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::engine::render) struct BoundSlice {
    buffer: HandleId,
    offset: wgpu::BufferAddress,
    size: wgpu::BufferAddress,
}

impl BoundSlice {
    #[inline]
    pub(in crate::engine::render) fn of(slice: &wgpu::BufferSlice<'_>) -> Self {
        Self {
            buffer: HandleId::of(slice.buffer()),
            offset: slice.offset(),
            size: slice.size(),
        }
    }
}

pub(in crate::engine::render) type BoundBindGroup = (HandleId, SmallVec<[wgpu::DynamicOffset; 2]>);

#[inline]
pub(in crate::engine::render) fn update_bound_bind_group(
    slot: &mut Option<BoundBindGroup>,
    bg_id: HandleId,
    offsets: &[wgpu::DynamicOffset],
) -> bool {
    match slot {
        Some((bound_bg, bound_offsets)) if *bound_bg == bg_id => {
            if bound_offsets.as_slice() == offsets {
                false
            } else {
                bound_offsets.clear();
                bound_offsets.extend_from_slice(offsets);
                true
            }
        }
        _ => {
            *slot = Some((bg_id, SmallVec::from_slice(offsets)));
            true
        }
    }
}

pub(in crate::engine::render) fn update_extra_bind_group(
    extra: &mut SmallVec<[(u32, BoundBindGroup); 0]>,
    index: u32,
    bg_id: HandleId,
    offsets: &[wgpu::DynamicOffset],
) -> bool {
    if let Some((_, bound)) = extra.iter_mut().find(|(slot, _)| *slot == index) {
        if bound.0 == bg_id {
            if bound.1.as_slice() == offsets {
                false
            } else {
                bound.1.clear();
                bound.1.extend_from_slice(offsets);
                true
            }
        } else {
            *bound = (bg_id, SmallVec::from_slice(offsets));
            true
        }
    } else {
        extra.push((index, (bg_id, SmallVec::from_slice(offsets))));
        true
    }
}

#[inline]
pub(in crate::engine::render) fn update_bound_slice(
    slot: &mut Option<BoundSlice>,
    next: BoundSlice,
) -> bool {
    if *slot == Some(next) {
        false
    } else {
        *slot = Some(next);
        true
    }
}

pub(in crate::engine::render) fn update_extra_vertex_buffer(
    extra: &mut SmallVec<[(u32, BoundSlice); 0]>,
    slot_idx: u32,
    next: BoundSlice,
) -> bool {
    if let Some((_, bound)) = extra.iter_mut().find(|(slot, _)| *slot == slot_idx) {
        if *bound == next {
            false
        } else {
            *bound = next;
            true
        }
    } else {
        extra.push((slot_idx, next));
        true
    }
}
