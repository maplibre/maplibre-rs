//! End-to-end headless GPU pixel, live-refresh, and 3D picking tests for MLT v2 landmark meshes.
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic))]

mod fixtures;
mod live;
mod query;
mod render;
