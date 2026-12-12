// Pure style subresource preload & worker fetch deduplication helpers.
// Safe to import from main-thread modules, dedicated workers, and Node unit tests.

const UTF8 = new TextEncoder();

/**
 * Encodes a font stack name identically to Rust `glyph_url`.
 * @param {string} font
 * @returns {string}
 */
export function encodeGlyphFont(font) {
    const bytes = UTF8.encode(String(font));
    let out = "";
    for (let i = 0; i < bytes.length; i++) {
        const b = bytes[i];
        const unreserved =
            (b >= 0x30 && b <= 0x39)
            || (b >= 0x41 && b <= 0x5a)
            || (b >= 0x61 && b <= 0x7a)
            || b === 0x2d
            || b === 0x5f
            || b === 0x2e
            || b === 0x7e;
        out += unreserved
            ? String.fromCharCode(b)
            : `%${b.toString(16).toUpperCase().padStart(2, "0")}`;
    }
    return out;
}

/**
 * Builds a glyph PBF URL from a template, font stack, and block start.
 * @param {string} template
 * @param {string} font
 * @param {number} [range=0]
 * @returns {string}
 */
export function glyphUrl(template, font, range = 0) {
    const encoded = encodeGlyphFont(font).replace(/\+/g, "%20");
    return template
        .replace("{fontstack}", encoded)
        .replace("{range}", `${range}-${range + 255}`);
}

/**
 * Formats a sprite URL with scale suffix and extension before any query string.
 * @param {string} url
 * @param {string} scaleSuffix
 * @param {string} extension
 * @returns {string}
 */
export function spriteUrlWithScale(url, scaleSuffix, extension) {
    const qIdx = url.indexOf("?");
    const path = qIdx >= 0 ? url.slice(0, qIdx) : url;
    const query = qIdx >= 0 ? url.slice(qIdx + 1) : null;
    const suffix = !scaleSuffix || path.endsWith(scaleSuffix) ? "" : scaleSuffix;
    return query !== null
        ? `${path}${suffix}.${extension}?${query}`
        : `${path}${suffix}.${extension}`;
}

/** @param {unknown} value @returns {value is string} */
function isHttpUrl(value) {
    return typeof value === "string" && (value.startsWith("https://") || value.startsWith("http://"));
}

/** @param {unknown} textFont @returns {string | null} */
function extractStaticFontStack(textFont) {
    if (typeof textFont === "string" && textFont.length > 0) {
        return textFont;
    }
    if (!Array.isArray(textFont) || textFont.length === 0) {
        return null;
    }
    const items =
        textFont[0] === "literal" && Array.isArray(textFont[1]) ? textFont[1] : textFont;
    if (items.length === 0 || !items.every(item => typeof item === "string" && item.length > 0)) {
        return null;
    }
    return items.join(",");
}

/**
 * @typedef {Object} StylePreloadPlan
 * @property {string[]} tileJsonUrls
 * @property {string[]} spriteJsonUrls
 * @property {string[]} spritePngUrls
 * @property {string[]} glyphUrls
 */

/**
 * Extracts deduplicated HTTP TileJSON, sprite, and 0-255 font range URLs from style JSON.
 * @param {unknown} styleJson
 * @param {number} [pixelRatio=1]
 * @returns {StylePreloadPlan}
 */
export function extractStylePreloadPlan(styleJson, pixelRatio = 1) {
    /** @type {StylePreloadPlan} */
    const empty = {tileJsonUrls: [], spriteJsonUrls: [], spritePngUrls: [], glyphUrls: []};
    if (!styleJson) return empty;
    /** @type {any} */
    let style = styleJson;
    if (typeof styleJson === "string") {
        try {
            style = JSON.parse(styleJson);
        } catch {
            return empty;
        }
    }
    if (!style || typeof style !== "object" || Array.isArray(style)) {
        return empty;
    }

    const tileJsonSeen = new Set();
    /** @type {string[]} */
    const tileJsonUrls = [];
    if (style.sources && typeof style.sources === "object" && !Array.isArray(style.sources)) {
        for (const src of Object.values(style.sources)) {
            if (src && typeof src === "object" && isHttpUrl(src.url) && !tileJsonSeen.has(src.url)) {
                tileJsonSeen.add(src.url);
                tileJsonUrls.push(src.url);
            }
        }
    }

    let hasSymbols = false;
    /** @type {string[]} */
    const stacks = [];
    if (Array.isArray(style.layers)) {
        for (const layer of style.layers) {
            if (!layer || typeof layer !== "object" || layer.type !== "symbol") continue;
            if (layer.layout?.visibility === "none") continue;
            hasSymbols = true;
            const textField = layer.layout?.["text-field"] ?? layer.paint?.["text-field"];
            const textFont = layer.layout?.["text-font"] ?? layer.paint?.["text-font"];
            if (textField != null && textFont != null && stacks.length < 4) {
                const stack = extractStaticFontStack(textFont);
                if (stack && !stacks.includes(stack)) {
                    stacks.push(stack);
                }
            }
        }
    }

    /** @type {string[]} */
    const spriteJsonUrls = [];
    /** @type {string[]} */
    const spritePngUrls = [];
    /** @type {string[]} */
    const glyphUrls = [];
    if (!hasSymbols) {
        return {tileJsonUrls, spriteJsonUrls, spritePngUrls, glyphUrls};
    }

    const scaleSuffix = pixelRatio > 1 ? "@2x" : "";
    /** @type {string[]} */
    const rawSprites = [];
    if (typeof style.sprite === "string") {
        rawSprites.push(style.sprite);
    } else if (Array.isArray(style.sprite)) {
        for (const entry of style.sprite) {
            if (entry && typeof entry === "object" && typeof entry.url === "string") {
                rawSprites.push(entry.url);
            }
        }
    }
    const spriteSeen = new Set();
    for (const url of rawSprites) {
        if (!isHttpUrl(url)) continue;
        const jsonUrl = spriteUrlWithScale(url, scaleSuffix, "json");
        const pngUrl = spriteUrlWithScale(url, scaleSuffix, "png");
        if (!spriteSeen.has(jsonUrl)) {
            spriteSeen.add(jsonUrl);
            spriteJsonUrls.push(jsonUrl);
            spritePngUrls.push(pngUrl);
        }
    }

    if (isHttpUrl(style.glyphs)) {
        const glyphSeen = new Set();
        for (const stack of stacks) {
            const url = glyphUrl(style.glyphs, stack, 0);
            if (!glyphSeen.has(url)) {
                glyphSeen.add(url);
                glyphUrls.push(url);
            }
        }
    }

    return {tileJsonUrls, spriteJsonUrls, spritePngUrls, glyphUrls};
}

/**
 * Decodes a PNG ArrayBuffer once using ImageBitmap + OffscreenCanvas into RGBA bytes.
 * @param {ArrayBuffer} buffer
 * @returns {Promise<{width: number, height: number, rgba: Uint8Array} | null>}
 */
export async function decodeSpritePngRgba(buffer) {
    if (
        typeof createImageBitmap !== "function"
        || typeof OffscreenCanvas !== "function"
        || typeof Blob !== "function"
    ) {
        return null;
    }
    let bitmap = null;
    try {
        bitmap = await createImageBitmap(new Blob([buffer], {type: "image/png"}));
        const width = bitmap.width | 0;
        const height = bitmap.height | 0;
        if (width <= 0 || height <= 0) return null;
        const canvas = new OffscreenCanvas(width, height);
        const ctx = canvas.getContext("2d");
        if (!ctx) return null;
        ctx.drawImage(bitmap, 0, 0);
        const img = ctx.getImageData(0, 0, width, height);
        const src = img.data;
        const copy = new Uint8Array(src.byteLength);
        copy.set(new Uint8Array(src.buffer, src.byteOffset, src.byteLength));
        return {width, height, rgba: copy};
    } catch {
        return null;
    } finally {
        bitmap?.close?.();
    }
}

/**
 * @param {typeof fetch} fetchFn
 * @param {string} url
 * @param {AbortSignal | undefined} signal
 * @returns {Promise<ArrayBuffer | null>}
 */
async function fetchArrayBufferSafe(fetchFn, url, signal) {
    try {
        const res = await fetchFn(url, signal ? {mode: "cors", signal} : {mode: "cors"});
        if (!res || !res.ok) return null;
        return await res.arrayBuffer();
    } catch {
        return null;
    }
}

/**
 * @typedef {Object} PreloadStyleOptions
 * @property {number} [pixelRatio=1]
 * @property {AbortSignal} [signal]
 * @property {typeof fetch} [fetchFn]
 * @property {(buffer: ArrayBuffer) => Promise<{width: number, height: number, rgba: Uint8Array} | null>} [decodeImage]
 * @property {(plan: StylePreloadPlan) => void} [onBegin]
 * @property {(url: string, buffer: ArrayBuffer | null) => void} [onTileJson]
 * @property {(url: string, buffer: ArrayBuffer | null) => void} [onSpriteJson]
 * @property {(url: string, payload: {width: number, height: number, rgba: Uint8Array, rawBuffer: ArrayBuffer}) => void} [onSpriteImage]
 * @property {(url: string, buffer: ArrayBuffer | null) => void} [onSpritePngRaw]
 * @property {(url: string, buffer: ArrayBuffer | null) => void} [onGlyph]
 */

/**
 * Concurrently fetches style TileJSON, sprites, and 0-255 glyphs once and delivers each result.
 * @param {unknown} styleJson
 * @param {PreloadStyleOptions} [options]
 * @returns {Promise<void>}
 */
export async function preloadStyleAssets(styleJson, options = {}) {
    const fetchFn = options.fetchFn ?? globalThis.fetch?.bind(globalThis);
    if (typeof fetchFn !== "function") return;
    const decodeImage = options.decodeImage ?? decodeSpritePngRgba;
    const plan = extractStylePreloadPlan(styleJson, options.pixelRatio ?? 1);
    const allCount =
        plan.tileJsonUrls.length
        + plan.spriteJsonUrls.length
        + plan.spritePngUrls.length
        + plan.glyphUrls.length;
    if (allCount === 0) return;

    options.onBegin?.(plan);

    const started = new Set();
    /** @type {Array<Promise<void>>} */
    const tasks = [];

    for (const url of plan.tileJsonUrls) {
        if (started.has(url)) continue;
        started.add(url);
        tasks.push(
            fetchArrayBufferSafe(fetchFn, url, options.signal).then(buf => {
                options.onTileJson?.(url, buf);
            }),
        );
    }
    for (const url of plan.spriteJsonUrls) {
        if (started.has(url)) continue;
        started.add(url);
        tasks.push(
            fetchArrayBufferSafe(fetchFn, url, options.signal).then(buf => {
                options.onSpriteJson?.(url, buf);
            }),
        );
    }
    for (const url of plan.spritePngUrls) {
        if (started.has(url)) continue;
        started.add(url);
        tasks.push(
            fetchArrayBufferSafe(fetchFn, url, options.signal).then(async buf => {
                if (!buf) {
                    options.onSpritePngRaw?.(url, null);
                    return;
                }
                const decoded = await decodeImage(buf);
                if (decoded && decoded.rgba?.byteLength > 0) {
                    options.onSpriteImage?.(url, {...decoded, rawBuffer: buf});
                } else {
                    options.onSpritePngRaw?.(url, buf);
                }
            }),
        );
    }
    for (const url of plan.glyphUrls) {
        if (started.has(url)) continue;
        started.add(url);
        tasks.push(
            fetchArrayBufferSafe(fetchFn, url, options.signal).then(buf => {
                options.onGlyph?.(url, buf);
            }),
        );
    }

    await Promise.all(tasks);
}

/** @param {RequestInfo | URL} input @returns {{url: string, method: string, hasRange: boolean}} */
function inspectFetchRequest(input, init) {
    if (typeof input === "string") {
        const headers = init?.headers;
        const hasRange = headers instanceof Headers
            ? headers.has("range")
            : Array.isArray(headers)
                ? headers.some(([k]) => String(k).toLowerCase() === "range")
                : Boolean(headers && typeof headers === "object" && Object.keys(headers).some(k => k.toLowerCase() === "range"));
        return {url: input, method: String(init?.method ?? "GET").toUpperCase(), hasRange};
    }
    if (input instanceof URL) {
        return {url: input.href, method: String(init?.method ?? "GET").toUpperCase(), hasRange: false};
    }
    if (input && typeof input === "object" && typeof input.url === "string") {
        const method = String(init?.method ?? input.method ?? "GET").toUpperCase();
        const hasRange = Boolean(input.headers?.has?.("range"));
        return {url: input.url, method, hasRange};
    }
    return {url: "", method: "GET", hasRange: false};
}

/**
 * Intercepts simple GET fetches for in-flight preloaded URLs inside workers so workers wait on
 * the single main-thread preload instead of issuing duplicate network requests.
 * @param {any} [scope=globalThis]
 */
export function installPreloadFetchInterceptor(scope = globalThis) {
    const origFetch = scope.fetch?.bind(scope);
    /** @type {Map<string, {promise: Promise<ArrayBuffer | null>, resolve: (buf: ArrayBuffer | null) => void}>} */
    const pending = new Map();

    if (typeof origFetch === "function") {
        scope.fetch = (input, init) => {
            if (pending.size === 0) {
                return origFetch(input, init);
            }
            const {url, method, hasRange} = inspectFetchRequest(input, init);
            const entry = url ? pending.get(url) : undefined;
            if (!entry || method !== "GET" || hasRange) {
                return origFetch(input, init);
            }
            return entry.promise.then(buf => {
                if (buf instanceof ArrayBuffer) {
                    return new Response(buf.slice(0), {status: 200});
                }
                return origFetch(input, init);
            });
        };
    }

    return {
        /** @param {string[]} urls */
        begin(urls) {
            if (!Array.isArray(urls)) return;
            for (const url of urls) {
                if (typeof url !== "string" || url.length === 0 || pending.has(url)) continue;
                /** @type {(buf: ArrayBuffer | null) => void} */
                let resolve = () => {};
                const promise = new Promise(r => {
                    resolve = r;
                });
                pending.set(url, {promise, resolve});
            }
        },
        /** @param {string} url @param {ArrayBuffer | null} buffer */
        deliver(url, buffer) {
            const entry = pending.get(url);
            if (!entry) return;
            pending.delete(url);
            entry.resolve(buffer);
        },
        reset() {
            for (const entry of pending.values()) {
                entry.resolve(null);
            }
            pending.clear();
        },
        get pendingSize() {
            return pending.size;
        },
    };
}
