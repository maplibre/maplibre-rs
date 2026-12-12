use super::{
    MemoryBudget, MemoryPressure, CRITICAL_MEMORY_BYTES, DRAPE_TEXTURES_WHEN_CRITICAL,
    DRAPE_TEXTURES_WHEN_LOW, DRAPE_TEXTURE_LIMIT, LOW_MEMORY_BYTES, TILES_IN_FLIGHT_WHEN_CRITICAL,
    TILES_IN_FLIGHT_WHEN_LOW,
};

#[test]
fn an_unknown_budget_only_holds_the_texture_cap() {
    let budget = MemoryBudget::default();
    assert!(!budget.is_tight());
    assert!(budget.allows_drape_texture(DRAPE_TEXTURE_LIMIT - 1));
    assert!(!budget.allows_drape_texture(DRAPE_TEXTURE_LIMIT));
}

#[test]
fn a_low_budget_allows_no_new_texture_and_a_few_tiles_in_flight() {
    let budget = MemoryBudget {
        available_bytes: Some(LOW_MEMORY_BYTES - 1),
    };
    assert_eq!(budget.pressure(), MemoryPressure::Low);
    assert!(budget.is_tight());
    assert!(budget.allows_drape_texture(DRAPE_TEXTURES_WHEN_LOW - 1));
    assert!(!budget.allows_drape_texture(DRAPE_TEXTURES_WHEN_LOW));
    assert_eq!(budget.tiles_in_flight_allowed(24), TILES_IN_FLIGHT_WHEN_LOW);
    let roomy = MemoryBudget {
        available_bytes: Some(LOW_MEMORY_BYTES),
    };
    assert_eq!(roomy.pressure(), MemoryPressure::Comfortable);
    assert!(roomy.allows_drape_texture(0));
    assert_eq!(roomy.tiles_in_flight_allowed(24), 24);
}

#[test]
fn a_critical_budget_keeps_minimum_tiles_in_flight_without_starving() {
    let budget = MemoryBudget {
        available_bytes: Some(CRITICAL_MEMORY_BYTES - 1),
    };
    assert_eq!(budget.pressure(), MemoryPressure::Critical);
    assert_eq!(
        budget.tiles_in_flight_allowed(24),
        TILES_IN_FLIGHT_WHEN_CRITICAL
    );
    assert!(budget.allows_drape_texture(DRAPE_TEXTURES_WHEN_CRITICAL - 1));
    assert!(!budget.allows_drape_texture(DRAPE_TEXTURES_WHEN_CRITICAL));
}

#[test]
fn oscillating_host_reports_cannot_switch_drape_covering_each_frame() {
    let mut tracker = super::MemoryBudgetTracker::default();
    assert_eq!(tracker.update(Some(2 << 30)).drape_textures_allowed(), 64);
    for megabytes in [990, 1046, 981, 1100, 997, 1200, 1041] {
        let budget = tracker.update(Some(megabytes << 20));
        assert_eq!(budget.pressure(), MemoryPressure::Low);
        assert_eq!(budget.drape_textures_allowed(), DRAPE_TEXTURES_WHEN_LOW);
    }
    assert_eq!(
        tracker.update(Some(1600 << 20)).drape_textures_allowed(),
        64
    );
    assert_eq!(
        tracker.update(Some(400 << 20)).pressure(),
        MemoryPressure::Critical
    );
    assert_eq!(
        tracker.update(Some(600 << 20)).pressure(),
        MemoryPressure::Critical
    );
    assert_eq!(
        tracker.update(Some(800 << 20)).pressure(),
        MemoryPressure::Low
    );
}

#[test]
fn a_frame_admits_its_allowance_and_the_first_upload_of_each_kind() {
    use super::{FrameUploads, UploadKind::*, FRAME_UPLOAD_BYTES, IMAGE_UPLOAD_FLOOR_BYTES};
    let geometry_share = FRAME_UPLOAD_BYTES - IMAGE_UPLOAD_FLOOR_BYTES;
    let mut frame = FrameUploads::default();
    assert!(frame.take(Geometry, geometry_share - 10));
    assert!(
        !frame.take(Geometry, 11),
        "geometry leaves the images their floor"
    );
    assert!(frame.take(Geometry, 10));
    assert!(
        frame.take(Image, IMAGE_UPLOAD_FLOOR_BYTES),
        "images keep their floor"
    );
    assert!(!frame.take(Image, 1));
    assert_eq!(frame.used(), FRAME_UPLOAD_BYTES);

    frame.reset();
    assert!(
        frame.take(Geometry, 2 * FRAME_UPLOAD_BYTES),
        "one oversized layer is admitted"
    );
    assert!(!frame.take(Geometry, 1));
    assert!(
        frame.take(Image, 2 * FRAME_UPLOAD_BYTES),
        "and one oversized texture"
    );
    assert!(!frame.take(Image, 1));
}

#[test]
fn images_use_what_geometry_leaves() {
    use super::{FrameUploads, UploadKind::*, FRAME_UPLOAD_BYTES};
    let mut frame = FrameUploads::default();
    assert!(frame.take(Image, FRAME_UPLOAD_BYTES - 1));
    assert!(frame.take(Image, 1));
    assert!(!frame.take(Image, 1));
    assert!(frame.take(Geometry, 1), "geometry still starts");
    assert!(!frame.take(Geometry, 1));
}

#[test]
fn can_take_probes_allowance_without_burning_budget_on_saturated_uploads() {
    use super::{FrameUploads, UploadKind::*, FRAME_UPLOAD_BYTES, IMAGE_UPLOAD_FLOOR_BYTES};
    let geometry_share = FRAME_UPLOAD_BYTES - IMAGE_UPLOAD_FLOOR_BYTES;
    let mut frame = FrameUploads::default();
    assert!(frame.can_take(Geometry, 2 * FRAME_UPLOAD_BYTES));
    assert_eq!(frame.used(), 0, "can_take must not consume allowance");
    assert!(frame.take(Geometry, geometry_share - 4));
    assert!(!frame.can_take(Geometry, 8));
    assert!(frame.can_take(Geometry, 4));
}

#[test]
fn uncovered_tiles_get_emergency_moving_upload_headroom_past_soft_cap() {
    use super::{
        FrameUploads, MOVING_GEOMETRY_UPLOAD_BYTES, MOVING_UNCOVERED_UPLOADS_PER_FRAME,
        MOVING_UPLOADS_PER_FRAME,
    };
    let mut frame = FrameUploads::default();
    frame.set_moving(true);
    for _ in 0..MOVING_UPLOADS_PER_FRAME {
        frame.count_geometry_tile();
    }
    assert!(
        frame.geometry_tiles_exhausted_for(false),
        "covered refinement tiles stop at soft moving cap"
    );
    assert!(
        !frame.geometry_tiles_exhausted_for(true),
        "uncovered hole-filling tiles continue up to emergency moving cap"
    );
    assert!(frame.take_geometry(MOVING_GEOMETRY_UPLOAD_BYTES, false));
    assert!(!frame.can_take_geometry(1024, false));
    assert!(
        frame.can_take_geometry(1024, true),
        "uncovered tiles retain byte headroom past covered moving cap"
    );
    while !frame.geometry_tiles_exhausted_for(true) {
        frame.count_geometry_tile();
    }
    assert!(frame.geometry_tiles_exhausted_for(true));
    assert_eq!(frame.geometry_tiles, MOVING_UNCOVERED_UPLOADS_PER_FRAME);
}

#[test]
fn wasm_boot_and_post_boot_pacing_cap_burst_uploads_while_preserving_progress() {
    use std::time::Duration;

    use super::{
        geometry_limits_for_platform, FrameUploads, WASM_BOOT_GEOMETRY_UPLOAD_BYTES,
        WASM_BOOT_UPLOADS_PER_FRAME, WASM_MOVING_GEOMETRY_UPLOAD_BYTES,
        WASM_MOVING_UNCOVERED_GEOMETRY_UPLOAD_BYTES, WASM_MOVING_UNCOVERED_UPLOADS_PER_FRAME,
        WASM_MOVING_UPLOADS_PER_FRAME, WASM_SDF_UPLOAD_TIME_BUDGET_US,
        WASM_VECTOR_UPLOAD_TIME_BUDGET_US,
    };

    assert_eq!(
        geometry_limits_for_platform(false, false, false, true),
        (WASM_BOOT_UPLOADS_PER_FRAME, WASM_BOOT_GEOMETRY_UPLOAD_BYTES)
    );
    assert_eq!(
        (WASM_BOOT_UPLOADS_PER_FRAME, WASM_BOOT_GEOMETRY_UPLOAD_BYTES),
        (6, 5 << 20)
    );
    assert_eq!(
        geometry_limits_for_platform(false, true, false, true),
        (2, 1 << 20)
    );
    assert_eq!(
        geometry_limits_for_platform(true, true, false, true),
        (
            WASM_MOVING_UPLOADS_PER_FRAME,
            WASM_MOVING_GEOMETRY_UPLOAD_BYTES
        )
    );
    assert_eq!(
        (
            WASM_MOVING_UPLOADS_PER_FRAME,
            WASM_MOVING_GEOMETRY_UPLOAD_BYTES
        ),
        (2, 1536 << 10)
    );
    assert_eq!(
        geometry_limits_for_platform(true, true, true, true),
        (
            WASM_MOVING_UNCOVERED_UPLOADS_PER_FRAME,
            WASM_MOVING_UNCOVERED_GEOMETRY_UPLOAD_BYTES
        )
    );
    assert_eq!(
        (
            WASM_MOVING_UNCOVERED_UPLOADS_PER_FRAME,
            WASM_MOVING_UNCOVERED_GEOMETRY_UPLOAD_BYTES
        ),
        (4, 2560 << 10)
    );
    assert_eq!(
        FrameUploads::upload_time_budget_for_platform(
            false,
            false,
            true,
            WASM_VECTOR_UPLOAD_TIME_BUDGET_US
        ),
        Some(Duration::from_micros(4_000))
    );
    assert_eq!(
        FrameUploads::upload_time_budget_for_platform(
            false,
            true,
            true,
            WASM_VECTOR_UPLOAD_TIME_BUDGET_US
        ),
        Some(Duration::from_micros(1_800))
    );
    assert_eq!(
        FrameUploads::upload_time_budget_for_platform(
            true,
            true,
            true,
            WASM_VECTOR_UPLOAD_TIME_BUDGET_US
        ),
        Some(Duration::from_micros(1_000))
    );
    assert_eq!(
        FrameUploads::upload_time_budget_for_platform(
            false,
            false,
            true,
            WASM_SDF_UPLOAD_TIME_BUDGET_US
        ),
        Some(Duration::from_micros(1_000))
    );
    assert_eq!(
        FrameUploads::upload_time_budget_for_platform(
            false,
            true,
            true,
            WASM_SDF_UPLOAD_TIME_BUDGET_US
        ),
        Some(Duration::from_micros(750))
    );
    assert_eq!(
        FrameUploads::upload_time_budget_for_platform(
            true,
            true,
            true,
            WASM_SDF_UPLOAD_TIME_BUDGET_US
        ),
        Some(Duration::from_micros(400))
    );

    let mut frame = FrameUploads::default();
    // Cold boot: capped at 6 tiles / 5 MiB on wasm, still admitting an oversized first tile.
    assert!(frame.can_take_geometry_for_platform(WASM_BOOT_GEOMETRY_UPLOAD_BYTES + 1, false, true));
    for _ in 0..(WASM_BOOT_UPLOADS_PER_FRAME - 1) {
        frame.count_geometry_tile();
    }
    assert!(!frame.geometry_tiles_exhausted_for_platform(false, true));
    frame.count_geometry_tile();
    assert!(frame.geometry_tiles_exhausted_for_platform(false, true));

    // Once camera moves, `post_boot` persists across `reset()` and caps stationary bursts to 2 tiles / 1 MiB.
    frame.set_moving(true);
    assert!(frame.is_post_boot());
    frame.reset();
    assert!(!frame.is_moving());
    assert!(frame.is_post_boot());
    for _ in 0..2 {
        assert!(!frame.geometry_tiles_exhausted_for_platform(false, true));
        frame.count_geometry_tile();
    }
    assert!(frame.geometry_tiles_exhausted_for_platform(false, true));
    assert!(frame.can_take_geometry_for_platform(512 << 10, false, true));
    frame.take_geometry(512 << 10, false);
    frame.set_moving(false);
    // Remaining 512 KiB fits in 1 MiB (`512 KiB + 512 KiB`), 512 KiB + 1 does not.
    assert!(frame.can_take_geometry_for_platform(512 << 10, false, true));
    assert!(!frame.can_take_geometry_for_platform((512 << 10) + 1, false, true));
}

#[cfg(all(feature = "headless", not(target_arch = "wasm32")))]
mod uploads;
