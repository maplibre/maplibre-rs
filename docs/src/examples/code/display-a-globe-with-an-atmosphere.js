export default async function style() {
    return {
        'version': 8,
        'projection': {
            'type': 'globe'
        },
        'sources': {
            'satellite': {
                'tiles': ['https://tiles.maps.eox.at/wmts/1.0.0/s2cloudless-2025_3857/default/g/{z}/{y}/{x}.jpg'],
                'type': 'raster',
                'attribution': '<a href="https://s2maps.eu" target="_blank">Sentinel-2 cloudless</a> by <a href="https://eox.at" target="_blank">EOX IT Services GmbH</a> (Contains modified Copernicus Sentinel data 2024 &amp; 2025)'
            },
        },
        'layers': [
            {
                'id': 'Satellite',
                'type': 'raster',
                'source': 'satellite',
            },
        ],
        'sky': {
            'atmosphere-blend': [
                'interpolate',
                ['linear'],
                ['zoom'],
                0, 1,
                5, 1,
                7, 0
            ]
        },
        'light': {
            'anchor': 'map',
            'position': [1.5, 90, 80]
        },
        'center': [137.9150899566626, 36.25956997955441],
        'zoom': 0
    };
}
