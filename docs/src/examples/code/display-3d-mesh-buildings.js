export default async function style() {
    const style = await (await fetch('https://tiles.openfreemap.org/styles/bright')).json();
    style.projection = { type: 'globe' };
    style.center = [7.7501, 48.5818];
    style.zoom = 16.5;
    style.pitch = 58;
    style.bearing = -32;

    const meshTilesUrl = new URL('../assets/strasbourg-mesh/{z}/{x}/{y}.mlt', import.meta.url)
        .href
        .replace(/%7B/g, '{')
        .replace(/%7D/g, '}');

    style.sources['strasbourg-mesh'] = {
        type: 'vector',
        tiles: [meshTilesUrl],
        minzoom: 15,
        maxzoom: 15,
        bounds: [7.746, 48.579, 7.753, 48.584],
        attribution:
            '<a href="https://data.strasbourg.eu/explore/dataset/odata3d_maquette_2022/" target="_blank">' +
            '&copy; Ville et Eurom&eacute;tropole de Strasbourg &mdash; Maquette 3D 2022 (Licence Ouverte v2.0)</a>'
    };

    const labelLayer = style.layers.findIndex(
        (layer) => layer.type === 'symbol' && layer.layout?.['text-field']
    );
    style.layers.splice(labelLayer < 0 ? style.layers.length : labelLayer, 0, {
        id: 'strasbourg-lod2-mesh',
        type: 'mesh',
        source: 'strasbourg-mesh',
        'source-layer': 'buildings',
        minzoom: 14,
        paint: {
            'mesh-color': [
                'case',
                ['>=', ['get', 'height'], 80], '#c98a73',
                ['==', ['get', 'part'], 'roof'], '#b85d43',
                '#e8dfd1'
            ],
            'mesh-opacity': 1
        }
    });
    return style;
}

export function run(map) {
    const panel = document.createElement('div');
    panel.style.cssText =
        'position:absolute;top:10px;left:10px;padding:8px 12px;border-radius:6px;' +
        'background:rgba(15,23,42,0.84);color:#f8fafc;font:12px/1.5 system-ui,sans-serif;' +
        'box-shadow:0 2px 8px rgba(0,0,0,0.28);pointer-events:none;max-width:280px;';
    panel.textContent = 'Click a 3D building to inspect its height and ID.';
    document.body.append(panel);

    map.on('click', async (event) => {
        const features = await map.queryRenderedFeatures(event.point, {
            layers: ['strasbourg-lod2-mesh']
        });
        const hit = features[0];
        if (!hit) {
            panel.textContent = 'Click a 3D building to inspect its height and ID.';
            return;
        }
        const props = hit.properties ?? {};
        const title = props.name ? `${props.name} (${props.building_id})` : `Building ${props.building_id ?? hit.id}`;
        const height = typeof props.height === 'number' ? `${props.height.toFixed(1)} m` : 'n/a';
        panel.textContent = `${title} · Height: ${height}`;
    });
}
