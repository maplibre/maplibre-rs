export default async function style() {
    return {
        'version': 8,
        'sources': {
            'satellite': {
                'type': 'raster',
                'tiles': [
                    'https://tiles.maps.eox.at/wmts/1.0.0/s2cloudless-2025_3857/default/g/{z}/{y}/{x}.jpg'
                ],
                'tileSize': 256,
                'attribution': '<a href="https://s2maps.eu" target="_blank">Sentinel-2 cloudless</a> by <a href="https://eox.at" target="_blank">EOX IT Services GmbH</a> (Contains modified Copernicus Sentinel data 2024 &amp; 2025)'
            }
        },
        'layers': [{
            'id': 'satellite',
            'type': 'raster',
            'source': 'satellite'
        }],
        'projection': {
            'type': 'globe'
        },
        'center': [137.9150899566626, 36.25956997955441],
        'zoom': 9
    };
}
