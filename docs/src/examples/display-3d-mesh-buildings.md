# Display 3D Mesh Buildings

Render high-precision LoD2 3D buildings from an MLT v2 `Meshes` vector tile source with per-triangle roof/wall coloring and 3D click picking.

Data: [Maquette 3D 2022](https://data.strasbourg.eu/explore/dataset/odata3d_maquette_2022/) — © Ville et Eurométropole de Strasbourg ([Licence Ouverte v2.0](https://www.etalab.gouv.fr/wp-content/uploads/2017/04/ETALAB-Licence-Ouverte-v2.0.pdf)).

<div class="example-map">
  <iframe src="./demo/index.html?example=../code/display-3d-mesh-buildings.js" title="Display 3D Mesh Buildings" loading="lazy" allow="fullscreen"></iframe>
</div>

<div class="example-code-tabs">

```rust,no_run
{{#include code/display-3d-mesh-buildings.rs}}
```

```js
{{#include code/display-3d-mesh-buildings.js}}
```

```html
{{#include code/display-3d-mesh-buildings.html}}
```

</div>
