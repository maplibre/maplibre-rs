use std::path::PathBuf;

use maplibre::{
    projection::{ProjectionSpecification, ProjectionType},
    render::settings::WgpuSettings,
    style::{
        layer::{LayerPaint, MeshPaint, StyleLayer, StyleProperty},
        source::{Source, VectorSource},
        Style,
    },
};
use maplibre_winit::{run_headed_map, HeadedMapOptions, WinitMapWindowConfig};
use serde_json::json;

const BASE_STYLE_URL: &str = "https://tiles.openfreemap.org/styles/bright";
const MESH_TILES_URL: &str =
    "https://maplibre.org/maplibre-rs/docs/book/examples/assets/strasbourg-mesh/{z}/{x}/{y}.mlt";

pub fn build_style(mut style: Style) -> Style {
    style.projection = Some(ProjectionSpecification {
        projection_type: ProjectionType::Globe,
    });
    style.center = Some([7.7501, 48.5818]);
    style.zoom = Some(16.5);
    style.pitch = Some(58.0);
    style.bearing = Some(-32.0);

    style.sources.insert(
        "strasbourg-mesh".to_string(),
        Source::Vector(VectorSource {
            tiles: Some(vec![MESH_TILES_URL.to_string()]),
            minzoom: Some(15),
            maxzoom: Some(15),
            bounds: Some([7.746, 48.579, 7.753, 48.584]),
            attribution: Some(
                "© Ville et Eurométropole de Strasbourg — Maquette 3D 2022 (Licence Ouverte v2.0)"
                    .to_string(),
            ),
            ..Default::default()
        }),
    );

    let label_layer_index = style
        .layers
        .iter()
        .position(|layer| {
            matches!(
                &layer.paint,
                Some(LayerPaint::Symbol(symbol)) if symbol.text_field.is_some()
            )
        })
        .unwrap_or(style.layers.len());

    style.layers.insert(
        label_layer_index,
        StyleLayer {
            id: "strasbourg-lod2-mesh".to_string(),
            type_: "mesh".to_string(),
            source: Some("strasbourg-mesh".to_string()),
            source_layer: Some("buildings".to_string()),
            minzoom: Some(14.0),
            paint: Some(LayerPaint::Mesh(MeshPaint {
                mesh_color: Some(StyleProperty::parse(&json!([
                    "case",
                    [">=", ["get", "height"], 80],
                    "#c98a73",
                    ["==", ["get", "part"], "roof"],
                    "#b85d43",
                    "#e8dfd1"
                ]))),
                mesh_opacity: Some(StyleProperty::Constant(1.0)),
                ..Default::default()
            })),
            ..Default::default()
        },
    );

    for (index, layer) in style.layers.iter_mut().enumerate() {
        layer.index = index as u32 + 1;
    }
    style
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let base: Style = maplibre::platform::run_multithreaded(async {
        reqwest::get(BASE_STYLE_URL).await?.json().await
    })?;
    let style = build_style(base);

    run_headed_map(
        Some(PathBuf::from("./maplibre-cache")),
        WinitMapWindowConfig::new("Display 3D Mesh Buildings".to_string()),
        WgpuSettings::default(),
        style,
        HeadedMapOptions::default(),
    )?;
    Ok(())
}
