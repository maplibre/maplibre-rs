//! Property evaluation capabilities of each paint path.

use super::{
    Evaluation::{Density, Elevation, Feature, Progress, Zoom},
    LayerValidation,
};
use crate::style::{
    layer::LayerPaint,
    property::{NumberList, StyleProperty},
};

impl LayerValidation<'_> {
    pub(super) fn paint(&mut self, paint: &LayerPaint) {
        match paint {
            LayerPaint::Background(p) => {
                self.property("paint.background-color", p.background_color.as_ref(), Zoom);
                self.property(
                    "paint.background-opacity",
                    p.background_opacity.as_ref(),
                    Zoom,
                );
            }
            LayerPaint::Fill(p) => {
                self.property("paint.fill-color", p.fill_color.as_ref(), Feature);
                self.property("paint.fill-opacity", p.fill_opacity.as_ref(), Feature);
                self.property(
                    "paint.fill-outline-color",
                    p.fill_outline_color.as_ref(),
                    Feature,
                );
            }
            LayerPaint::FillExtrusion(p) => self.fill_extrusion(p),
            LayerPaint::Line(p) => self.line(p),
            LayerPaint::Circle(p) => self.circle(p),
            LayerPaint::Hillshade(p) => self.hillshade(p),
            LayerPaint::ColorRelief(p) => {
                self.property(
                    "paint.color-relief-opacity",
                    p.color_relief_opacity.as_ref(),
                    Zoom,
                );
                self.property(
                    "paint.color-relief-color",
                    p.color_relief_color.as_ref(),
                    Elevation,
                );
            }
            LayerPaint::Heatmap(p) => self.heatmap(p),
            LayerPaint::Symbol(p) => self.symbol(p),
            LayerPaint::Raster(p) => self.raster(p),
            LayerPaint::Mesh(p) => {
                self.property("paint.mesh-color", p.mesh_color.as_ref(), Feature);
                self.property("paint.mesh-opacity", p.mesh_opacity.as_ref(), Feature);
            }
            LayerPaint::Custom(_) => {}
        }
    }

    fn fill_extrusion(&mut self, p: &crate::style::layer::FillExtrusionPaint) {
        self.property(
            "paint.fill-extrusion-color",
            p.fill_extrusion_color.as_ref(),
            super::Evaluation::FeatureElevation,
        );
        if p.uses_elevation_color()
            && p.fill_extrusion_color
                .as_ref()
                .is_some_and(|color| !color.is_feature_constant())
        {
            self.unsupported(
                "paint.fill-extrusion-color",
                "elevation-based fill-extrusion-color cannot also read feature properties",
            );
        }
        self.property(
            "paint.fill-extrusion-height",
            p.fill_extrusion_height.as_ref(),
            Feature,
        );
        self.property(
            "paint.fill-extrusion-base",
            p.fill_extrusion_base.as_ref(),
            Feature,
        );
        self.property(
            "paint.fill-extrusion-base-datum",
            p.fill_extrusion_base_datum.as_ref(),
            Feature,
        );
        self.property(
            "paint.fill-extrusion-height-datum",
            p.fill_extrusion_height_datum.as_ref(),
            Feature,
        );
        self.property(
            "paint.fill-extrusion-part",
            p.fill_extrusion_part.as_ref(),
            Feature,
        );
        self.property(
            "paint.fill-extrusion-rounded-corner-distance",
            p.fill_extrusion_rounded_corner_distance.as_ref(),
            Feature,
        );
        self.property(
            "paint.fill-extrusion-opacity",
            p.fill_extrusion_opacity.as_ref(),
            Feature,
        );
        self.property(
            "paint.fill-extrusion-ambient-occlusion-intensity",
            p.fill_extrusion_ambient_occlusion_intensity.as_ref(),
            Zoom,
        );
        self.property(
            "paint.fill-extrusion-ambient-occlusion-radius",
            p.fill_extrusion_ambient_occlusion_radius.as_ref(),
            Zoom,
        );
        self.property(
            "paint.fill-extrusion-ambient-occlusion-wall-radius",
            p.fill_extrusion_ambient_occlusion_wall_radius.as_ref(),
            Zoom,
        );
    }

    fn line(&mut self, p: &crate::style::layer::LinePaint) {
        self.property("paint.line-color", p.line_color.as_ref(), Feature);
        self.property("paint.line-opacity", p.line_opacity.as_ref(), Feature);
        self.property("paint.line-gradient", p.line_gradient.as_ref(), Progress);
        self.property("paint.line-offset", p.line_offset.as_ref(), Feature);
        self.property("paint.line-gap-width", p.line_gap_width.as_ref(), Feature);
        self.property("paint.line-blur", p.line_blur.as_ref(), Feature);
        self.property("paint.line-width", p.line_width.as_ref(), Feature);
        self.property("paint.line-elevation", p.line_elevation.as_ref(), Feature);
        self.property(
            "paint.line-elevation-datum",
            p.line_elevation_datum.as_ref(),
            Feature,
        );
        if let Some(value) = &p.line_dasharray {
            self.property(
                "paint.line-dasharray",
                Some(&StyleProperty::<NumberList>::parse(value)),
                Zoom,
            );
        }
    }

    fn heatmap(&mut self, p: &crate::style::heatmap::HeatmapPaint) {
        self.property("paint.heatmap-radius", p.heatmap_radius.as_ref(), Feature);
        self.property("paint.heatmap-weight", p.heatmap_weight.as_ref(), Feature);
        self.property(
            "paint.heatmap-intensity",
            p.heatmap_intensity.as_ref(),
            Zoom,
        );
        self.property("paint.heatmap-opacity", p.heatmap_opacity.as_ref(), Zoom);
        self.property("paint.heatmap-color", p.heatmap_color.as_ref(), Density);
    }

    fn circle(&mut self, p: &crate::style::circle::CirclePaint) {
        self.property("paint.circle-color", p.circle_color.as_ref(), Feature);
        self.property("paint.circle-radius", p.circle_radius.as_ref(), Feature);
        self.property("paint.circle-opacity", p.circle_opacity.as_ref(), Feature);
        self.property("paint.circle-blur", p.circle_blur.as_ref(), Feature);
        self.property(
            "paint.circle-stroke-width",
            p.circle_stroke_width.as_ref(),
            Feature,
        );
        self.property(
            "paint.circle-stroke-color",
            p.circle_stroke_color.as_ref(),
            Feature,
        );
        self.property(
            "paint.circle-stroke-opacity",
            p.circle_stroke_opacity.as_ref(),
            Feature,
        );
    }

    fn hillshade(&mut self, p: &crate::style::hillshade::HillshadePaint) {
        self.property(
            "paint.hillshade-illumination-direction",
            p.hillshade_illumination_direction.as_ref(),
            Zoom,
        );
        self.property(
            "paint.hillshade-illumination-altitude",
            p.hillshade_illumination_altitude.as_ref(),
            Zoom,
        );
        self.property(
            "paint.hillshade-shadow-color",
            p.hillshade_shadow_color.as_ref(),
            Zoom,
        );
        self.property(
            "paint.hillshade-highlight-color",
            p.hillshade_highlight_color.as_ref(),
            Zoom,
        );
        self.property(
            "paint.hillshade-accent-color",
            p.hillshade_accent_color.as_ref(),
            Zoom,
        );
        self.property(
            "paint.hillshade-exaggeration",
            p.hillshade_exaggeration.as_ref(),
            Zoom,
        );
    }

    fn raster(&mut self, p: &crate::style::layer::RasterPaint) {
        self.property("paint.raster-opacity", p.raster_opacity.as_ref(), Zoom);
        self.property(
            "paint.raster-brightness-min",
            p.raster_brightness_min.as_ref(),
            Zoom,
        );
        self.property(
            "paint.raster-brightness-max",
            p.raster_brightness_max.as_ref(),
            Zoom,
        );
        self.property("paint.raster-contrast", p.raster_contrast.as_ref(), Zoom);
        self.property(
            "paint.raster-hue-rotate",
            p.raster_hue_rotate.as_ref(),
            Zoom,
        );
        self.property(
            "paint.raster-saturation",
            p.raster_saturation.as_ref(),
            Zoom,
        );
    }
}
