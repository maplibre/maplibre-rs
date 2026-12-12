import * as maplibre from "../wasm/maplibre_tile_worker"
import {initializeWorkerWasm} from "../wasm-worker-instance.mjs";
import {decodeBatchAttempt, partitionBatchWords, registerBatchCalls} from "./st-call-batch.mjs";
import {installPreloadFetchInterceptor} from "../style-preload.mjs";

type BatchAttempts = ArrayLike<bigint> & Iterable<bigint>

type CallMessage =
    | { type: 'call', procedure_tag: number, attempt: bigint, style_revision: bigint, input: string }
    | {
        type: 'call',
        attempt: bigint,
        style_revision: bigint,
        x: number,
        y: number,
        meta: number,
        pixel_ratio: number,
        input?: undefined,
    }

type MessageData = { type: 'wasm_init', module: WebAssembly.Module, port?: MessagePort, replayMessages?: MessageData[] }
    | { type: 'kernel_config', config: string }
    | { type: 'quiesce', minIdleMs?: number }
    | CallMessage
    | { type: 'call_batch', words: Uint32Array }
    | { type: 'style', revision: bigint, style: string, prefetch?: boolean }
    | { type: 'cancel', attempt: bigint }
    | { type: 'cancel_batch', attempts: BatchAttempts }
    | { type: 'image_provider_modules', urls: string[] }
    | { type: 'preload_begin', urls: string[] }
    | { type: 'preload_asset', url: string, buffer: ArrayBuffer | null }
    | { type: 'preload_sprite_rgba', url: string, width: number, height: number, rgba: ArrayBuffer, rawBuffer?: ArrayBuffer | null }

const preloadInterceptor = installPreloadFetchInterceptor(self);
let preloadedBootStyle = false;
let wasmReady = false;
let replaying = false;
let activeCalls = 0;
let lastActivityMs = performance.now();
let boundReplyPort: MessagePort | null = null;
let lastKernelConfig: string | null = null;
let lastStyle: { revision: bigint, style: string } | null = null;
const pendingWasmSeeds: Array<() => void> = [];

const runOrQueueWasmSeed = (fn: () => void) => {
    if (wasmReady) {
        fn();
    } else {
        pendingWasmSeeds.push(fn);
    }
};

let initialised: Promise<maplibre.InitOutput> = null

// Settles once `wasm_init` has started the module, which may come after the provider modules.
let markStarted: () => void
const started = new Promise<void>(resolve => markStarted = resolve)

// Tile calls wait for the host's image providers, so no label is laid out without them.
let providersRegistered: Promise<void> = Promise.resolve()

interface TileWorkerCalls {
    set_style(revision: bigint, style: string, prefetch?: boolean): void
    process(procedure_tag: number, style_revision: bigint, input: string): Promise<void>
    process_tile(
        attempt: bigint,
        style_revision: bigint,
        x: number,
        y: number,
        meta: number,
        pixel_ratio: number,
    ): Promise<void>
    process_tile_batch(words: Uint32Array): void
    cancel(attempt: bigint): boolean
    cancel_batch(attempts: BatchAttempts): void
    finish_failed(attempt: bigint): void
    active_call_count?(): number
}

// The calls this worker runs, made once the module has started.
let calls: TileWorkerCalls = null

// Calls received but not yet started, so a cancel that arrives while one waits can drop it.
const waiting = new Map<bigint, { cancelled: boolean }>()

/** Imports each module and lets its default export register image providers in this worker. */
const registerProviders = async (urls: string[]) => {
    await started
    await initialised
    for (const url of urls) {
        const module = await import(/* @vite-ignore */ url)
        await module.default({registerImageProvider: maplibre["register_image_provider"]})
    }
}

/** The calls this worker runs, made once the module has started. */
const workerCalls = (): TileWorkerCalls => {
    if (!calls) {
        const TileWorkerCallsCtor = maplibre["TileWorkerCalls"] as unknown as new () => TileWorkerCalls;
        if (!TileWorkerCallsCtor) {
            throw Error("TileWorkerCalls is not defined. Maybe the Rust build used the wrong build configuration.")
        }
        calls = new TileWorkerCallsCtor()
    }
    return calls
}

const postToHost = (msg: unknown, transfer?: Transferable[]) => {
    const hostPost = self.postMessage as unknown as (message: unknown, transfer?: Transferable[]) => void;
    if (transfer) {
        hostPost(msg, transfer);
    } else {
        hostPost(msg);
    }
};

const handleMessage = async (message: MessageEvent<MessageData>) => {
    // Calls and cancels are noted before any await: the port delivers them in order, but
    // their handlers resume in the order their awaits settle.
    let call: { cancelled: boolean } = null
    let batchWaiting: Array<{ idx: number, attempt: bigint, entry: { cancelled: boolean } }> = null
    let batchCancels: bigint[] = null
    if (message.data.type === 'call') {
        call = {cancelled: false}
        waiting.set(message.data.attempt, call)
    } else if (message.data.type === 'call_batch') {
        batchWaiting = registerBatchCalls(message.data.words, waiting)
    } else if (message.data.type === 'cancel') {
        const waitingCall = waiting.get(message.data.attempt)
        if (waitingCall) {
            waitingCall.cancelled = true
            return
        }
    } else if (message.data.type === 'cancel_batch') {
        for (const attempt of message.data.attempts) {
            const waitingCall = waiting.get(attempt)
            if (waitingCall) {
                waitingCall.cancelled = true
            } else {
                (batchCancels ??= []).push(attempt)
            }
        }
        if (!batchCancels) {
            return
        }
    }

    if (message.data.type === 'quiesce') {
        const minIdleMs = Math.max(0, Number(message.data.minIdleMs ?? 0));
        const idleMs = performance.now() - lastActivityMs;
        const rustActive = calls?.active_call_count?.() ?? 0;
        if (
            !wasmReady
            || replaying
            || activeCalls > 0
            || rustActive > 0
            || waiting.size > 0
            || !boundReplyPort
            || idleMs < minIdleMs
        ) {
            postToHost({type: 'quiesce_aborted'});
            return;
        }
        const port = boundReplyPort;
        boundReplyPort = null;
        port.onmessage = null;
        (maplibre as any).bind_worker_reply_port?.(null);
        postToHost(
            {
                type: 'port_released',
                port,
                kernelConfig: lastKernelConfig,
                style: lastStyle,
            },
            [port],
        );
        return;
    }

    if (message.data.type === 'preload_begin') {
        preloadedBootStyle = true;
        preloadInterceptor.begin(message.data.urls);
        return
    }
    if (message.data.type === 'preload_asset') {
        const {url, buffer} = message.data;
        preloadInterceptor.deliver(url, buffer);
        if (buffer) {
            const bytes = new Uint8Array(buffer);
            runOrQueueWasmSeed(() => {
                (maplibre as any).seed_preloaded_asset?.(url, bytes);
            });
        }
        return
    }
    if (message.data.type === 'preload_sprite_rgba') {
        const {url, width, height, rgba, rawBuffer} = message.data;
        preloadInterceptor.deliver(url, rawBuffer ?? null);
        const rgbaBytes = new Uint8Array(rgba);
        runOrQueueWasmSeed(() => {
            (maplibre as any).seed_preloaded_sprite_rgba?.(url, width, height, rgbaBytes);
        });
        return
    }

    if (message.data.type === 'image_provider_modules') {
        providersRegistered = registerProviders(message.data.urls).catch(err => {
            globalThis.reportError?.(err);
        })
        return
    }

    if (initialised) {
        // This will queue further commands up until the module is fully initialised:
        await initialised;
    }

    const type = message.data.type;
    if (type === 'wasm_init') {
        const data = message.data;
        const port = data.port;
        const replayMessages = data.replayMessages;
        boundReplyPort = port ?? null;
        let module = data.module;
        const initPromise = initializeWorkerWasm(module, undefined).then(out => {
            if (port) {
                (maplibre as any).bind_worker_reply_port?.(port);
            }
            wasmReady = true;
            lastActivityMs = performance.now();
            for (const seed of pendingWasmSeeds.splice(0)) {
                seed();
            }
            return out;
        }).catch(err => {
            // Propagate failure to host `onerror`:
            globalThis.reportError?.(err);
            // Rethrow to keep promise rejected and prevent execution of further commands:
            throw err;
        });
        initialised = initPromise;
        if (port && !replayMessages?.length) {
            port.onmessage = handleMessage;
        }
        markStarted();
        if (replayMessages?.length) {
            replaying = true;
            initPromise.then(async () => {
                try {
                    for (const replay of replayMessages) {
                        await handleMessage({data: replay} as MessageEvent<MessageData>);
                    }
                    if (port && boundReplyPort === port) {
                        port.onmessage = handleMessage;
                    }
                } finally {
                    replaying = false;
                }
            }).catch(() => {
                replaying = false;
            });
        }
    } else if (type === 'call') {
        await providersRegistered;
        const data = message.data;
        waiting.delete(data.attempt)
        if (call.cancelled) {
            workerCalls().finish_failed(data.attempt);
            return
        }
        activeCalls++;
        lastActivityMs = performance.now();
        // WARNING: Do not modify data passed from Rust!
        try {
            if (typeof data.input === 'string') {
                const jsonCall = data as Extract<CallMessage, { input: string }>;
                await workerCalls().process(jsonCall.procedure_tag, jsonCall.style_revision, jsonCall.input);
            } else {
                const flat = data as Extract<CallMessage, { x: number }>;
                await workerCalls().process_tile(
                    flat.attempt,
                    flat.style_revision,
                    flat.x,
                    flat.y,
                    flat.meta,
                    flat.pixel_ratio,
                );
            }
        } catch (err) {
            workerCalls().finish_failed(data.attempt);
            globalThis.reportError?.(err);
        } finally {
            activeCalls = Math.max(0, activeCalls - 1);
            lastActivityMs = performance.now();
            if (activeCalls === 0 && waiting.size === 0) {
                postToHost({type: 'worker_idle'});
            }
        }
    } else if (type === 'call_batch') {
        await providersRegistered;
        const {words: filtered, cancelledAttempts} = partitionBatchWords(
            message.data.words,
            batchWaiting,
            waiting,
        );
        for (const attempt of cancelledAttempts) {
            workerCalls().finish_failed(attempt);
        }
        if (!filtered) {
            return;
        }
        lastActivityMs = performance.now();
        try {
            workerCalls().process_tile_batch(filtered);
        } catch (err) {
            for (let i = 0; i + 7 < filtered.length; i += 8) {
                workerCalls().finish_failed(decodeBatchAttempt(filtered, i));
            }
            globalThis.reportError?.(err);
        } finally {
            lastActivityMs = performance.now();
            postToHost({type: 'worker_activity', inFlight: activeCalls});
        }
    } else if (type === 'style') {
        // Ordered behind `providersRegistered` like `call`, so queued startup calls see their
        // style revision before later style updates can evict it.
        await providersRegistered;
        lastStyle = {revision: message.data.revision, style: message.data.style};
        lastActivityMs = performance.now();
        const shouldPrefetch =
            (message.data.prefetch ?? true)
            && !(preloadedBootStyle && message.data.revision === 1n);
        workerCalls().set_style(message.data.revision, message.data.style, shouldPrefetch)
    } else if (type === 'cancel') {
        calls?.cancel(message.data.attempt)
    } else if (type === 'cancel_batch') {
        if (batchCancels && calls) {
            calls.cancel_batch(batchCancels);
        }
    } else if (type === 'kernel_config') {
        const data = message.data;
        lastKernelConfig = data.config;

        const set_kernel_config: (config: string) => void = maplibre["set_kernel_config"];

        if (!set_kernel_config) {
            throw Error("set_kernel_config is not defined. Maybe the Rust build used the wrong build configuration.")
        }


        set_kernel_config(data.config)
    }
}

onmessage = handleMessage;
