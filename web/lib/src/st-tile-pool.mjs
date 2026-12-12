export const DEFAULT_ST_WARM_FLOOR = 1;
export const DEFAULT_ST_IDLE_TIMEOUT_MS = 30_000;

const defaultNow = () =>
    typeof performance !== "undefined" && typeof performance.now === "function"
        ? performance.now()
        : Date.now();

/**
 * Manages idle worker reclamation and seamless on-demand respawn for single-threaded tile workers.
 *
 * Keeps at least `warmFloor` workers resident while reclaiming surplus workers idle longer than
 * `idleTimeoutMs` (or immediately on visibility-hidden notifications) without timers or polling.
 */
export const createStTileWorkerPool = ({
    totalCount,
    warmFloor = DEFAULT_ST_WARM_FLOOR,
    idleTimeoutMs = DEFAULT_ST_IDLE_TIMEOUT_MS,
    now = defaultNow,
    spawnWorker,
}) => {
    const floor = Math.max(1, Math.min(totalCount, warmFloor));
    const slots = Array.from({length: totalCount}, (_, slot) => ({
        slot,
        state: "uninitialized",
        initialized: false,
        worker: null,
        port: null,
        inFlight: 0,
        lastActiveMs: now(),
        lastKernelConfig: null,
        lastStyle: null,
    }));
    let closed = false;

    const detachWorker = (entry) => {
        const worker = entry.worker;
        entry.worker = null;
        if (worker) {
            worker.onmessage = null;
            worker.terminate();
        }
    };

    const bindHostChannel = (entry, worker) => {
        worker.onmessage = (event) => {
            handleWorkerHostMessage(entry.slot, event?.data);
        };
    };

    const respawnSlot = (slot, triggeringMessage) => {
        const entry = slots[slot];
        if (!entry || entry.state !== "reclaimed" || !entry.port) {
            return false;
        }
        const port = entry.port;
        entry.port = null;
        port.onmessage = null;
        if (closed) {
            port.close?.();
            return false;
        }
        const replayMessages = [];
        if (entry.lastKernelConfig !== null) {
            replayMessages.push({type: "kernel_config", config: entry.lastKernelConfig});
        }
        if (entry.lastStyle !== null && triggeringMessage?.type !== "style") {
            replayMessages.push({
                type: "style",
                revision: entry.lastStyle.revision,
                style: entry.lastStyle.style,
                prefetch: false,
            });
        }
        if (triggeringMessage !== undefined) {
            replayMessages.push(triggeringMessage);
        }
        const worker = spawnWorker(slot, port, replayMessages);
        entry.worker = worker;
        entry.state = "active";
        entry.initialized = true;
        entry.inFlight = 0;
        entry.lastActiveMs = now();
        bindHostChannel(entry, worker);
        return true;
    };

    const pruneIdleWorkers = (currentNow = now(), {forceAllSurplus = false} = {}) => {
        if (closed) return 0;
        let requested = 0;
        for (let i = totalCount - 1; i >= floor; i--) {
            const entry = slots[i];
            if (
                entry.state !== "active"
                || !entry.initialized
                || entry.inFlight > 0
                || !entry.worker
            ) {
                continue;
            }
            const idleMs = currentNow - entry.lastActiveMs;
            if (forceAllSurplus || idleMs >= idleTimeoutMs) {
                entry.state = "quiescing";
                entry.worker.postMessage({
                    type: "quiesce",
                    minIdleMs: forceAllSurplus ? 0 : idleTimeoutMs,
                });
                requested++;
            }
        }
        return requested;
    };

    const handleWorkerHostMessage = (slot, msg) => {
        const entry = slots[slot];
        if (!entry || !msg) return;
        if (closed) {
            if (msg.type === "port_released") {
                msg.port?.close?.();
            }
            return;
        }
        if (msg.type === "worker_activity") {
            const ts = now();
            entry.inFlight = Math.max(0, Number(msg.inFlight ?? 0));
            entry.lastActiveMs = ts;
            if (entry.state === "quiescing" && entry.inFlight > 0) {
                entry.state = "active";
            }
            if (entry.inFlight === 0) {
                pruneIdleWorkers(ts);
            }
            return;
        }
        if (msg.type === "worker_idle") {
            const ts = now();
            entry.inFlight = 0;
            entry.lastActiveMs = ts;
            pruneIdleWorkers(ts);
            return;
        }
        if (msg.type === "quiesce_aborted") {
            if (entry.state === "quiescing") {
                entry.state = "active";
                entry.lastActiveMs = now();
            }
            return;
        }
        if (msg.type === "port_released") {
            if (msg.kernelConfig !== undefined) {
                entry.lastKernelConfig = msg.kernelConfig;
            }
            if (msg.style !== undefined) {
                entry.lastStyle = msg.style;
            }
            detachWorker(entry);
            const port = msg.port ?? null;
            entry.port = port;
            entry.state = "reclaimed";
            entry.inFlight = 0;
            if (port) {
                port.onmessage = (ev) => {
                    respawnSlot(slot, ev?.data);
                };
                port.start?.();
            }
        }
    };

    return {
        attachInitialWorker(slot, worker) {
            const entry = slots[slot];
            if (!entry || closed) {
                worker.terminate();
                return;
            }
            entry.worker = worker;
            entry.state = "active";
            entry.inFlight = 0;
            entry.lastActiveMs = now();
            bindHostChannel(entry, worker);
        },
        markInitialized(slot) {
            const entry = slots[slot];
            if (entry) {
                entry.initialized = true;
                entry.lastActiveMs = now();
            }
        },
        recordActivity(slot, inFlight = 0, timestamp = now()) {
            const entry = slots[slot];
            if (!entry || closed) return;
            entry.inFlight = Math.max(0, Number(inFlight));
            entry.lastActiveMs = timestamp;
            if (entry.state === "quiescing" && entry.inFlight > 0) {
                entry.state = "active";
            }
            if (entry.inFlight === 0) {
                pruneIdleWorkers(timestamp);
            }
        },
        pruneIdleWorkers,
        respawnSlot,
        activeWorkers() {
            const live = [];
            for (const entry of slots) {
                if (entry.worker) live.push(entry.worker);
            }
            return live;
        },
        activeCount() {
            let count = 0;
            for (const entry of slots) {
                if (entry.worker) count++;
            }
            return count;
        },
        reclaimedCount() {
            let count = 0;
            for (const entry of slots) {
                if (entry.state === "reclaimed") count++;
            }
            return count;
        },
        getSlotState(slot) {
            const entry = slots[slot];
            if (!entry) return null;
            return {
                slot: entry.slot,
                state: entry.state,
                initialized: entry.initialized,
                inFlight: entry.inFlight,
                lastActiveMs: entry.lastActiveMs,
            };
        },
        terminateAll() {
            if (closed) return;
            closed = true;
            for (const entry of slots) {
                detachWorker(entry);
                if (entry.port) {
                    entry.port.onmessage = null;
                    entry.port.close?.();
                    entry.port = null;
                }
                entry.state = "closed";
            }
        },
    };
};
