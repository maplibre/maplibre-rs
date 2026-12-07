# Library Packaging

`maplibre` separates its platform-agnostic rendering and style engine from platform bindings so each target packages native idioms cleanly:

- **[Apple (iOS & macOS)](./library-packaging/apple.md)** — Static archive and `.xcframework` integration for UIKit and AppKit hosts.
- **[Android](./library-packaging/android.md)** — JNI / NDK native activity and AAR packaging.
- **[Web](./library-packaging/web.md)** — `cargo` + `wasm-bindgen` + `wasm-opt` + `esbuild` package (`web/lib/build.mjs`) emitting ESM, CJS, and IIFE bundles for WebGPU, WebGL2, and multithreaded Web Workers.
