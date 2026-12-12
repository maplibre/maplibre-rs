import assert from "node:assert/strict";
import test from "node:test";
import {
    extractStylePreloadPlan,
    glyphUrl,
    installPreloadFetchInterceptor,
    preloadStyleAssets,
    spriteUrlWithScale,
} from "../src/style-preload.mjs";

test("extractStylePreloadPlan extracts TileJSON, DPR-scaled sprites with queries, and <= 4 visible glyph stacks", () => {
    const style = {
        version: 8,
        sources: {
            openmaptiles: {
                type: "vector",
                url: "https://tiles.example.test/v3.json",
            },
            duplicate: {
                type: "vector",
                url: "https://tiles.example.test/v3.json",
            },
            localPmtiles: {
                type: "vector",
                url: "pmtiles://https://tiles.example.test/archive.pmtiles",
            },
        },
        sprite: [
            {id: "default", url: "https://sprites.example.test/ofm?v=2"},
            {id: "custom", url: "https://sprites.example.test/extra@2x"},
        ],
        glyphs: "https://fonts.example.test/{fontstack}/{range}.pbf",
        layers: [
            {
                id: "hidden-symbol",
                type: "symbol",
                layout: {
                    visibility: "none",
                    "text-field": "{name}",
                    "text-font": ["Hidden Font"],
                },
            },
            {
                id: "label-1",
                type: "symbol",
                layout: {
                    "text-field": "{name}",
                    "text-font": ["Noto Sans Regular", "Arial Unicode MS"],
                },
            },
            {
                id: "label-2",
                type: "symbol",
                layout: {
                    "text-field": "{name}",
                    "text-font": ["literal", ["Noto Sans Italic"]],
                },
            },
            {
                id: "label-3",
                type: "symbol",
                layout: {
                    "text-field": "{name}",
                    "text-font": ["Noto Sans Bold"],
                },
            },
            {
                id: "label-4",
                type: "symbol",
                layout: {
                    "text-field": "{name}",
                    "text-font": ["Roboto+Mono"],
                },
            },
            {
                id: "label-5-ignored-by-cap",
                type: "symbol",
                layout: {
                    "text-field": "{name}",
                    "text-font": ["Fifth Stack"],
                },
            },
        ],
    };

    const hiDpr = extractStylePreloadPlan(JSON.stringify(style), 2);
    assert.deepEqual(hiDpr.tileJsonUrls, ["https://tiles.example.test/v3.json"]);
    assert.deepEqual(hiDpr.spriteJsonUrls, [
        "https://sprites.example.test/ofm@2x.json?v=2",
        "https://sprites.example.test/extra@2x.json",
    ]);
    assert.deepEqual(hiDpr.spritePngUrls, [
        "https://sprites.example.test/ofm@2x.png?v=2",
        "https://sprites.example.test/extra@2x.png",
    ]);
    assert.deepEqual(hiDpr.glyphUrls, [
        "https://fonts.example.test/Noto%20Sans%20Regular%2CArial%20Unicode%20MS/0-255.pbf",
        "https://fonts.example.test/Noto%20Sans%20Italic/0-255.pbf",
        "https://fonts.example.test/Noto%20Sans%20Bold/0-255.pbf",
        "https://fonts.example.test/Roboto%2BMono/0-255.pbf",
    ]);

    const loDpr = extractStylePreloadPlan(style, 1);
    assert.deepEqual(loDpr.spriteJsonUrls, [
        "https://sprites.example.test/ofm.json?v=2",
        "https://sprites.example.test/extra@2x.json",
    ]);
    assert.deepEqual(loDpr.spritePngUrls, [
        "https://sprites.example.test/ofm.png?v=2",
        "https://sprites.example.test/extra@2x.png",
    ]);

    assert.equal(
        glyphUrl("https://cdn.test/{fontstack}/{range}.pbf", "Noto Sans/CJK"),
        "https://cdn.test/Noto%20Sans%2FCJK/0-255.pbf",
    );
    assert.equal(
        spriteUrlWithScale("https://cdn.test/sprite?tok=1", "@2x", "png"),
        "https://cdn.test/sprite@2x.png?tok=1",
    );
});

test("extractStylePreloadPlan handles malformed JSON, nullish inputs, and missing fields without throwing", () => {
    const empty = {tileJsonUrls: [], spriteJsonUrls: [], spritePngUrls: [], glyphUrls: []};
    assert.deepEqual(extractStylePreloadPlan(null), empty);
    assert.deepEqual(extractStylePreloadPlan(undefined), empty);
    assert.deepEqual(extractStylePreloadPlan("{not valid json"), empty);
    assert.deepEqual(extractStylePreloadPlan("[]"), empty);
    assert.deepEqual(
        extractStylePreloadPlan({version: 8, sprite: "asset://builtin", glyphs: "asset://{fontstack}/{range}.pbf"}),
        empty,
    );
});

test("preloadStyleAssets starts fetches immediately, deduplicates URLs, and handles HTTP failures non-fatally", async () => {
    const fetchedUrls = [];
    const delivered = {
        tileJson: [],
        spriteJson: [],
        spriteImage: [],
        spritePngRaw: [],
        glyph: [],
    };
    const fakePng = new Uint8Array([1, 2, 3, 4]).buffer;
    const style = {
        version: 8,
        sources: {
            v1: {type: "vector", url: "https://cdn.test/tiles.json"},
            v2: {type: "vector", url: "https://cdn.test/tiles.json"},
        },
        sprite: "https://cdn.test/ofm",
        glyphs: "https://cdn.test/fonts/{fontstack}/{range}.pbf",
        layers: [
            {
                id: "labels",
                type: "symbol",
                layout: {"text-field": "{name}", "text-font": ["Noto Sans Regular"]},
            },
        ],
    };

    await preloadStyleAssets(style, {
        pixelRatio: 2,
        fetchFn: async url => {
            fetchedUrls.push(url);
            if (url.endsWith("0-255.pbf")) {
                return {ok: false, status: 404, arrayBuffer: async () => new ArrayBuffer(0)};
            }
            if (url.endsWith(".png")) {
                return {ok: true, status: 200, arrayBuffer: async () => fakePng};
            }
            return {ok: true, status: 200, arrayBuffer: async () => new Uint8Array([9, 8]).buffer};
        },
        decodeImage: async () => ({width: 2, height: 2, rgba: new Uint8Array(16)}),
        onTileJson: (url, buf) => delivered.tileJson.push([url, buf?.byteLength ?? null]),
        onSpriteJson: (url, buf) => delivered.spriteJson.push([url, buf?.byteLength ?? null]),
        onSpriteImage: (url, payload) => delivered.spriteImage.push([url, payload.width, payload.height, payload.rgba.byteLength]),
        onSpritePngRaw: (url, buf) => delivered.spritePngRaw.push([url, buf?.byteLength ?? null]),
        onGlyph: (url, buf) => delivered.glyph.push([url, buf?.byteLength ?? null]),
    });

    assert.equal(fetchedUrls.length, 4);
    assert.deepEqual(delivered.tileJson, [["https://cdn.test/tiles.json", 2]]);
    assert.deepEqual(delivered.spriteJson, [["https://cdn.test/ofm@2x.json", 2]]);
    assert.deepEqual(delivered.spriteImage, [["https://cdn.test/ofm@2x.png", 2, 2, 16]]);
    assert.deepEqual(delivered.spritePngRaw, []);
    assert.deepEqual(delivered.glyph, [["https://cdn.test/fonts/Noto%20Sans%20Regular/0-255.pbf", null]]);
});

test("installPreloadFetchInterceptor deduplicates sprite and glyph fetches across 4 ST workers and falls back on null", async () => {
    const networkCalls = new Map();
    const networkFetch = async url => {
        networkCalls.set(url, (networkCalls.get(url) ?? 0) + 1);
        const body = new TextEncoder().encode(`net:${url}`).buffer;
        return new Response(body, {status: 200});
    };

    const workers = Array.from({length: 4}, () => {
        const scope = {fetch: networkFetch};
        const interceptor = installPreloadFetchInterceptor(scope);
        return {scope, interceptor};
    });

    const spriteJsonUrl = "https://cdn.test/ofm@2x.json";
    const spritePngUrl = "https://cdn.test/ofm@2x.png";
    const glyphOkUrl = "https://cdn.test/fonts/Noto%20Sans%20Regular/0-255.pbf";
    const glyphMissUrl = "https://cdn.test/fonts/Missing/0-255.pbf";

    const style = {
        version: 8,
        sources: {},
        sprite: "https://cdn.test/ofm",
        glyphs: "https://cdn.test/fonts/{fontstack}/{range}.pbf",
        layers: [
            {id: "l1", type: "symbol", layout: {"text-field": "{name}", "text-font": ["Noto Sans Regular"]}},
            {id: "l2", type: "symbol", layout: {"text-field": "{name}", "text-font": ["Missing"]}},
        ],
    };

    // Start concurrent worker fetches immediately while main-thread preload is in flight.
    let workerPromises = [];
    await preloadStyleAssets(style, {
        pixelRatio: 2,
        fetchFn: async url => {
            if (url === glyphMissUrl) {
                return {ok: false, status: 500, arrayBuffer: async () => new ArrayBuffer(0)};
            }
            return networkFetch(url);
        },
        decodeImage: async () => ({width: 1, height: 1, rgba: new Uint8Array([1, 2, 3, 4])}),
        onBegin: plan => {
            const urls = [...plan.spriteJsonUrls, ...plan.spritePngUrls, ...plan.glyphUrls];
            for (const w of workers) {
                w.interceptor.begin(urls);
            }
            workerPromises = workers.map(async w => {
                const [sj, sp, gOk, gMiss] = await Promise.all([
                    w.scope.fetch(spriteJsonUrl).then(r => r.arrayBuffer()),
                    w.scope.fetch(spritePngUrl).then(r => r.arrayBuffer()),
                    w.scope.fetch(glyphOkUrl).then(r => r.arrayBuffer()),
                    w.scope.fetch(glyphMissUrl).then(r => r.arrayBuffer()),
                ]);
                return [sj.byteLength, sp.byteLength, gOk.byteLength, gMiss.byteLength];
            });
        },
        onSpriteJson: (url, buf) => {
            for (const w of workers) w.interceptor.deliver(url, buf ? buf.slice(0) : null);
        },
        onSpriteImage: (url, payload) => {
            for (const w of workers) w.interceptor.deliver(url, payload.rawBuffer.slice(0));
        },
        onGlyph: (url, buf) => {
            for (const w of workers) w.interceptor.deliver(url, buf ? buf.slice(0) : null);
        },
    });

    const results = await Promise.all(workerPromises);
    assert.equal(results.length, 4);
    for (const row of results) {
        assert.ok(row.every(len => len > 0));
    }

    // Preloaded URLs hit the network once total across main + all 4 workers; failed preload falls back.
    assert.equal(networkCalls.get(spriteJsonUrl), 1);
    assert.equal(networkCalls.get(spritePngUrl), 1);
    assert.equal(networkCalls.get(glyphOkUrl), 1);
    assert.equal(networkCalls.get(glyphMissUrl), 4);
    for (const w of workers) {
        assert.equal(w.interceptor.pendingSize, 0);
    }
});
