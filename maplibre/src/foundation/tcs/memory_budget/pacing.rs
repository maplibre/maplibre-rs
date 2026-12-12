use super::{
    FRAME_UPLOAD_BYTES, IMAGE_UPLOAD_FLOOR_BYTES, NATIVE_MOVING_GEOMETRY_UPLOAD_BYTES,
    NATIVE_MOVING_UNCOVERED_GEOMETRY_UPLOAD_BYTES, NATIVE_MOVING_UNCOVERED_UPLOADS_PER_FRAME,
    NATIVE_MOVING_UPLOADS_PER_FRAME, NATIVE_UPLOADS_PER_FRAME, WASM_BOOT_GEOMETRY_UPLOAD_BYTES,
    WASM_BOOT_UPLOADS_PER_FRAME, WASM_MOVING_GEOMETRY_UPLOAD_BYTES,
    WASM_MOVING_UNCOVERED_GEOMETRY_UPLOAD_BYTES, WASM_MOVING_UNCOVERED_UPLOADS_PER_FRAME,
    WASM_MOVING_UPLOADS_PER_FRAME, WASM_POST_BOOT_GEOMETRY_UPLOAD_BYTES,
    WASM_POST_BOOT_UPLOADS_PER_FRAME,
};

const fn wasm_geometry_limits(
    moving: bool,
    post_boot: bool,
    uncovered: bool,
    full_bytes: usize,
) -> (usize, usize) {
    if moving {
        if uncovered {
            (
                WASM_MOVING_UNCOVERED_UPLOADS_PER_FRAME,
                WASM_MOVING_UNCOVERED_GEOMETRY_UPLOAD_BYTES,
            )
        } else {
            (
                WASM_MOVING_UPLOADS_PER_FRAME,
                WASM_MOVING_GEOMETRY_UPLOAD_BYTES,
            )
        }
    } else if post_boot {
        (
            WASM_POST_BOOT_UPLOADS_PER_FRAME,
            WASM_POST_BOOT_GEOMETRY_UPLOAD_BYTES,
        )
    } else {
        let boot_bytes = if WASM_BOOT_GEOMETRY_UPLOAD_BYTES < full_bytes {
            WASM_BOOT_GEOMETRY_UPLOAD_BYTES
        } else {
            full_bytes
        };
        (WASM_BOOT_UPLOADS_PER_FRAME, boot_bytes)
    }
}

const fn native_geometry_limits(
    moving: bool,
    uncovered: bool,
    full_bytes: usize,
) -> (usize, usize) {
    if moving {
        if uncovered {
            (
                NATIVE_MOVING_UNCOVERED_UPLOADS_PER_FRAME,
                NATIVE_MOVING_UNCOVERED_GEOMETRY_UPLOAD_BYTES,
            )
        } else {
            (
                NATIVE_MOVING_UPLOADS_PER_FRAME,
                NATIVE_MOVING_GEOMETRY_UPLOAD_BYTES,
            )
        }
    } else {
        (NATIVE_UPLOADS_PER_FRAME, full_bytes)
    }
}

pub(in crate::foundation::tcs::memory_budget) const fn geometry_limits_for_platform(
    moving: bool,
    post_boot: bool,
    uncovered: bool,
    is_wasm: bool,
) -> (usize, usize) {
    let full_bytes = FRAME_UPLOAD_BYTES - IMAGE_UPLOAD_FLOOR_BYTES;
    if is_wasm {
        wasm_geometry_limits(moving, post_boot, uncovered, full_bytes)
    } else {
        native_geometry_limits(moving, uncovered, full_bytes)
    }
}

pub(super) const fn select_phase_micros(
    moving: bool,
    post_boot: bool,
    (moving_us, settled_us, boot_us): (u64, u64, u64),
) -> u64 {
    if moving {
        moving_us
    } else if post_boot {
        settled_us
    } else {
        boot_us
    }
}

pub(super) fn stationary_geometry_cap(geometry_bytes: usize, image_bytes: usize) -> usize {
    let used = geometry_bytes + image_bytes;
    FRAME_UPLOAD_BYTES
        .saturating_sub(IMAGE_UPLOAD_FLOOR_BYTES.saturating_sub(image_bytes))
        .saturating_sub(used)
}

pub(super) fn image_upload_allowance(geometry_bytes: usize, image_bytes: usize) -> usize {
    let used = geometry_bytes + image_bytes;
    FRAME_UPLOAD_BYTES
        .saturating_sub(used)
        .max(IMAGE_UPLOAD_FLOOR_BYTES.saturating_sub(image_bytes))
}
