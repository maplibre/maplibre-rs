import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import test from 'node:test';
import {
    probeWebGpuAvailable,
    resetWebGpuProbeForTest,
    selectGraphicsBackend,
} from '../src/browser.ts';
import {releaseRustFlags, wasmTargetConfig} from '../build-flags.mjs';

test('selectGraphicsBackend chooses WebGL2 fallback when WebGPU is absent and WebGL2 is available', () => {
    assert.deepEqual(
        selectGraphicsBackend({
            webgl: false,
            hasWebGpu: false,
            hasWebGl: true,
            hasWebglFallbackModule: true,
        }),
        {backend: 'fallback-webgl2'},
    );
});

test('selectGraphicsBackend chooses WebGPU when available', () => {
    assert.deepEqual(
        selectGraphicsBackend({
            webgl: false,
            hasWebGpu: true,
            hasWebGl: true,
            hasWebglFallbackModule: true,
        }),
        {backend: 'webgpu'},
    );
});

test('selectGraphicsBackend returns typed error when neither WebGPU nor WebGL2 works', () => {
    const decision = selectGraphicsBackend({
        webgl: false,
        hasWebGpu: false,
        hasWebGl: false,
        hasWebglFallbackModule: true,
    });
    assert.equal(decision.backend, 'error');
});

test('selectGraphicsBackend falls back to WebGL2 on multithreaded non-COOP/COEP when WebGL is available', () => {
    assert.deepEqual(
        selectGraphicsBackend({
            webgl: false,
            hasWebGpu: true,
            hasWebGl: true,
            hasWebglFallbackModule: true,
            multithreaded: true,
            crossOriginIsolated: false,
            isSecureContext: true,
        }),
        {backend: 'fallback-webgl2'},
    );
    const err = selectGraphicsBackend({
        webgl: false,
        hasWebGpu: true,
        hasWebGl: false,
        hasWebglFallbackModule: true,
        multithreaded: true,
        crossOriginIsolated: false,
        isSecureContext: true,
    });
    assert.equal(err.backend, 'error');
});

test('probeWebGpuAvailable handles missing navigator.gpu or null adapter without throwing', async () => {
    resetWebGpuProbeForTest();
    assert.equal(await probeWebGpuAvailable(undefined), false);
    assert.equal(await probeWebGpuAvailable({}), false);
    assert.equal(
        await probeWebGpuAvailable({gpu: {requestAdapter: async () => null}}),
        false,
    );
    assert.equal(
        await probeWebGpuAvailable({gpu: {requestAdapter: async () => { throw new Error('denied'); }}}),
        false,
    );
    assert.equal(
        await probeWebGpuAvailable({gpu: {requestAdapter: async () => ({features: new Set()})}}),
        true,
    );
});

test('WebGL release builds preserve primitive/enum Debug formatting via -Zfmt-debug=shallow', () => {
    const webglMainFlags = releaseRustFlags({release: true, webgl: true});
    assert.ok(webglMainFlags.includes('-Zfmt-debug=shallow'));
    assert.ok(!webglMainFlags.includes('-Zfmt-debug=none'));
    assert.ok(wasmTargetConfig({release: true, webgl: true}).includes('-Zfmt-debug=shallow'));

    const webgpuFlags = releaseRustFlags({release: true, webgl: false});
    assert.ok(webgpuFlags.includes('-Zfmt-debug=none'));

    const workerFlags = releaseRustFlags({release: true, webgl: true, worker: true});
    assert.ok(workerFlags.includes('-Zfmt-debug=none'));
});

test('release WASM builds enable +simd128 and pass --enable-simd to wasm-opt', () => {
    const releaseVariants = [
        {release: true, webgl: false, multithreaded: false, worker: false},
        {release: true, webgl: false, multithreaded: false, worker: true},
        {release: true, webgl: true, multithreaded: false, worker: false},
        {release: true, webgl: false, multithreaded: true, worker: false},
    ];
    for (const opts of releaseVariants) {
        const cfg = wasmTargetConfig(opts);
        assert.ok(cfg.includes('+simd128'), `expected +simd128 in ${JSON.stringify(opts)}`);
    }

    assert.ok(!wasmTargetConfig({release: false, multithreaded: false}).includes('+simd128'));
    assert.ok(!wasmTargetConfig({release: false, multithreaded: true}).includes('+simd128'));

    const buildSource = readFileSync(new URL('../build.mjs', import.meta.url), 'utf8');
    assert.ok(buildSource.includes('"--enable-simd"'));
});
