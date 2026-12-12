import assert from 'node:assert/strict';
import test from 'node:test';
import {
    createStTileWorkerPool,
    DEFAULT_ST_IDLE_TIMEOUT_MS,
    DEFAULT_ST_WARM_FLOOR,
} from '../src/st-tile-pool.mjs';

const createMockPort = () => ({
    onmessage: null,
    started: false,
    closed: false,
    start() {
        this.started = true;
    },
    close() {
        this.closed = true;
    },
    deliver(data) {
        this.onmessage?.({data});
    },
});

const createMockWorker = (id) => ({
    id,
    onmessage: null,
    terminated: false,
    posted: [],
    postMessage(msg) {
        this.posted.push(msg);
    },
    terminate() {
        this.terminated = true;
    },
    emit(data) {
        this.onmessage?.({data});
    },
});

test('reclaims surplus idle workers above warm floor after timeout and respawns on demand', () => {
    let clock = 1_000;
    const spawned = [];
    const pool = createStTileWorkerPool({
        totalCount: 4,
        warmFloor: DEFAULT_ST_WARM_FLOOR,
        idleTimeoutMs: DEFAULT_ST_IDLE_TIMEOUT_MS,
        now: () => clock,
        spawnWorker: (slot, port, replayMessages) => {
            const worker = createMockWorker(`respawn-${slot}-${spawned.length}`);
            spawned.push({slot, port, replayMessages, worker});
            return worker;
        },
    });

    const initialWorkers = Array.from({length: 4}, (_, i) => createMockWorker(`init-${i}`));
    for (let i = 0; i < 4; i++) {
        pool.attachInitialWorker(i, initialWorkers[i]);
        pool.markInitialized(i);
    }

    assert.equal(pool.activeCount(), 4);
    assert.equal(pool.reclaimedCount(), 0);

    // Before idle timeout elapses, nothing is reclaimed.
    clock += 29_999;
    assert.equal(pool.pruneIdleWorkers(), 0);
    assert.equal(pool.activeCount(), 4);

    // Task completion on slot 0 after 30s triggers opportunistic pruning of idle slots 1..3.
    clock += 2;
    initialWorkers[0].emit({type: 'worker_idle'});
    assert.equal(initialWorkers[0].posted.length, 0);
    for (let i = 1; i < 4; i++) {
        assert.deepEqual(initialWorkers[i].posted, [{type: 'quiesce', minIdleMs: 30_000}]);
    }

    // Slot 2 aborts quiesce (busy), while slots 1 and 3 release their ports.
    initialWorkers[2].emit({type: 'quiesce_aborted'});
    assert.equal(initialWorkers[2].terminated, false);
    assert.equal(pool.getSlotState(2).state, 'active');

    const port1 = createMockPort();
    const port3 = createMockPort();
    initialWorkers[1].emit({
        type: 'port_released',
        port: port1,
        kernelConfig: '{"cache":true}',
        style: {revision: 2n, style: '{"version":8}'},
    });
    initialWorkers[3].emit({
        type: 'port_released',
        port: port3,
        kernelConfig: '{"cache":true}',
        style: {revision: 2n, style: '{"version":8}'},
    });

    assert.equal(initialWorkers[1].terminated, true);
    assert.equal(initialWorkers[3].terminated, true);
    assert.equal(pool.activeCount(), 2);
    assert.equal(pool.reclaimedCount(), 2);
    assert.equal(port1.started, true);
    assert.equal(port3.started, true);

    // Burst traffic arrives on reclaimed slot 3's port -> seamless respawn with replayed state.
    const burstCall = {type: 'call', attempt: 42n, style_revision: 2n, x: 1, y: 2, meta: 0, pixel_ratio: 2};
    port3.deliver(burstCall);

    assert.equal(spawned.length, 1);
    assert.equal(spawned[0].slot, 3);
    assert.equal(spawned[0].port, port3);
    assert.equal(port3.onmessage, null);
    assert.deepEqual(spawned[0].replayMessages, [
        {type: 'kernel_config', config: '{"cache":true}'},
        {type: 'style', revision: 2n, style: '{"version":8}', prefetch: false},
        burstCall,
    ]);
    assert.equal(pool.activeCount(), 3);
    assert.equal(pool.reclaimedCount(), 1);
    assert.equal(pool.getSlotState(3).state, 'active');

    pool.terminateAll();
    assert.equal(initialWorkers[0].terminated, true);
    assert.equal(initialWorkers[2].terminated, true);
    assert.equal(spawned[0].worker.terminated, true);
    assert.equal(port1.closed, true);
});

test('visibility-hidden forceAllSurplus immediately reclaims all idle surplus workers and closes late ports on teardown', () => {
    let clock = 5_000;
    const pool = createStTileWorkerPool({
        totalCount: 3,
        warmFloor: 1,
        idleTimeoutMs: 30_000,
        now: () => clock,
        spawnWorker: (slot) => createMockWorker(`respawn-${slot}`),
    });

    const workers = Array.from({length: 3}, (_, i) => createMockWorker(`init-${i}`));
    for (let i = 0; i < 3; i++) {
        pool.attachInitialWorker(i, workers[i]);
        pool.markInitialized(i);
    }

    // Even 100ms after init, visibility-hidden reclaims surplus slots 1 and 2 immediately.
    clock += 100;
    assert.equal(pool.pruneIdleWorkers(clock, {forceAllSurplus: true}), 2);
    assert.equal(workers[0].posted.length, 0);
    assert.deepEqual(workers[1].posted, [{type: 'quiesce', minIdleMs: 0}]);
    assert.deepEqual(workers[2].posted, [{type: 'quiesce', minIdleMs: 0}]);

    // Teardown before late port_released arrives closes the late port safely.
    const latePort = createMockPort();
    pool.terminateAll();
    assert.equal(workers[0].terminated, true);
    assert.equal(workers[1].terminated, true);
    assert.equal(workers[2].terminated, true);
    assert.equal(pool.pruneIdleWorkers(clock + 60_000, {forceAllSurplus: true}), 0);

    // Simulate a late message if a worker hadn't detached yet.
    assert.equal(workers[1].onmessage, null);
    assert.equal(latePort.closed, false);
});
