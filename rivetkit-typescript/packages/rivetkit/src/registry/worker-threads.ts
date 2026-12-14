// Host side of actor worker threads on Node.js and Bun. rivetkit-core decides when to start
// or stop a thread and which thread runs each actor; this module only creates and
// terminates `node:worker_threads` workers and reports when one exits.

import {
	getNodeOs,
	getNodePath,
	getNodeUrl,
	importNodeDependencies,
} from "@/utils/node";
import type { WorkerThreadsConfig } from "./config";
import { logger } from "./log";
import type { WorkerThreadRuntime } from "./runtime";

/** Set on `globalThis` inside every actor worker thread before it imports the entrypoint. */
export const WORKER_THREAD_MARKER = Symbol.for("rivetkit.workerThread");

/**
 * List on `globalThis` that collects the registries `setup()` creates. It exists only while
 * the bootstrap imports the entrypoint, which uses the only one when none is exported.
 */
export const WORKER_THREAD_REGISTRIES = Symbol.for(
	"rivetkit.workerThread.registries",
);

/** Method a `Registry` exposes so a worker thread can attach it to the main thread's pool. */
export const ATTACH_WORKER_THREAD = Symbol.for(
	"rivetkit.registry.attachWorkerThread",
);

export interface WorkerThreadData {
	poolId: string;
	workerId: number;
	entrypoint: string;
}

export interface WorkerThreadPool {
	/** At least one live worker has attached its actor factories. */
	hasReadyWorker(): boolean;
	/** Terminates every thread and waits a bounded time for them to exit. */
	close(): Promise<void>;
}

/**
 * `terminate()` stops a thread at its next JavaScript instruction, so a thread
 * still running past this is stuck in native code and waiting longer rarely helps.
 */
const WORKER_EXIT_TIMEOUT_MS = 2_000;

export function isActorWorkerThread(): boolean {
	return (
		(globalThis as Record<symbol, unknown>)[WORKER_THREAD_MARKER] === true
	);
}

const symbol = (value: symbol) =>
	`Symbol.for(${JSON.stringify(Symbol.keyFor(value))})`;

// Runs as an ES module inside each worker thread. It can import only builtins and absolute
// URLs, so it reaches RivetKit through the registry the entrypoint creates. An exported
// registry wins; otherwise the only registry setup() created while the entrypoint loaded.
const BOOTSTRAP_SOURCE = `
import { parentPort, workerData } from "node:worker_threads";
globalThis[${symbol(WORKER_THREAD_MARKER)}] = true;
const created = [];
globalThis[${symbol(WORKER_THREAD_REGISTRIES)}] = created;
const ATTACH = ${symbol(ATTACH_WORKER_THREAD)};
let entrypoint;
try {
	entrypoint = await import(workerData.entrypoint);
} finally {
	delete globalThis[${symbol(WORKER_THREAD_REGISTRIES)}];
}
const exported = [entrypoint.registry, entrypoint.default].find(
	(value) => typeof value?.[ATTACH] === "function",
);
const registry = exported ?? (created.length === 1 ? created[0] : undefined);
if (!registry) {
	throw new Error(
		created.length === 0
			? \`\${workerData.entrypoint} did not call setup() when imported. Every worker thread imports the worker thread entrypoint, by default the file that calls setup(). When setup() runs inside a function, set workerThreads.entrypoint to a module that calls setup() when imported.\`
			: \`\${workerData.entrypoint} called setup() \${created.length} times. Export the registry the worker threads should run as "registry" or as the default export.\`,
	);
}
// Node reports listener bind errors on the next tick. Let those surface before attaching.
await new Promise((resolve) => setImmediate(resolve));
await registry[ATTACH](workerData);
parentPort.postMessage("rivetkit.workerReady");
// Keep the thread alive while it hosts actors. The main thread terminates it.
parentPort.on("message", () => {});
`;

/**
 * Returns the file that called `boundary`, as a file URL or absolute path, or
 * `undefined` when it is not a file (a REPL or `eval`). Frames up to and
 * including the topmost call to `boundary` are skipped, so RivetKit's own frames
 * never count. Works in Node.js and Bun for ESM, CommonJS, and TypeScript loaders.
 *
 * Bun drops the frame of a function that returns `setup()`'s result right away, so for
 * `function make() { return setup(...) }` or `const r = setup(...); return r;` it returns
 * the file that called `make` (measured on Bun 1.4.2). Node.js returns the file of `make`.
 */
export function callerFile(
	boundary: (...args: never[]) => unknown,
): string | undefined {
	if (typeof Error.captureStackTrace !== "function") return;
	const previous = Error.prepareStackTrace;
	let frames: unknown;
	try {
		Error.prepareStackTrace = (_error, callSites) => callSites;
		const holder: { stack?: unknown } = {};
		Error.captureStackTrace(holder, boundary);
		// V8 builds the stack when it is first read, so read it before restoring.
		frames = holder.stack;
	} finally {
		Error.prepareStackTrace = previous;
	}
	if (!Array.isArray(frames)) return;
	// Skip runtime frames without a file, such as Array.prototype.map in `configs.map(setup)`.
	const file = (frames as NodeJS.CallSite[])
		.map((frame) => frame.getFileName())
		.find((name) => !!name);
	if (!file || !/^(file:|\/|[A-Za-z]:[\\/]|\\\\)/.test(file)) return;
	return file;
}

interface PoolThread {
	worker: import("node:worker_threads").Worker;
	exited: Promise<void>;
	terminating: boolean;
	ready: boolean;
}

export async function startWorkerThreadPool(
	threads: WorkerThreadRuntime,
	config: WorkerThreadsConfig & { entrypoint: string },
): Promise<WorkerThreadPool> {
	// Loads the built-ins behind the `getNode*` helpers, unless registry setup already did.
	importNodeDependencies();
	const { Worker } = await import("node:worker_threads");
	const entrypoint = resolveEntrypoint(config.entrypoint);
	const bootstrapUrl = new URL(
		`data:text/javascript,${encodeURIComponent(BOOTSTRAP_SOURCE)}`,
	);
	const pool = new Map<number, PoolThread>();
	let poolId: string | undefined;
	let closed = false;

	const spawnWorker = (workerId: number) => {
		if (closed || poolId === undefined) {
			threads.workerStopped(workerId, "the worker pool is closed");
			return;
		}
		const data: WorkerThreadData = { poolId, workerId, entrypoint };
		let worker: PoolThread["worker"];
		try {
			worker = new Worker(bootstrapUrl, {
				name: `rivetkit-actors-${workerId}`,
				workerData: data,
				resourceLimits: {
					maxYoungGenerationSizeMb: MAX_YOUNG_GENERATION_MB,
				},
			});
		} catch (error) {
			threads.workerStopped(workerId, describeError(error));
			return;
		}
		let failure: string | undefined;
		worker.on("message", (message) => {
			const thread = pool.get(workerId);
			if (thread && message === "rivetkit.workerReady") {
				thread.ready = true;
			}
		});
		worker.on("error", (error) => {
			failure = describeError(error);
			if ((error as NodeJS.ErrnoException).code === "EADDRINUSE") {
				failure += ` Every worker imports ${entrypoint}. Move the HTTP listener to a separate server file that imports the registry.`;
				logger().error({ workerId, error }, failure);
				return;
			}
			logger().error({ workerId, error }, "actor worker thread failed");
		});
		const exited = new Promise<void>((resolve) => {
			worker.once("exit", (code) => {
				pool.delete(workerId);
				threads.workerStopped(
					workerId,
					failure ?? `worker thread exited with code ${code}`,
				);
				resolve();
			});
		});
		pool.set(workerId, {
			worker,
			exited,
			terminating: false,
			ready: false,
		});
	};

	// The pool asks again until the thread has exited, so a request that fails, or that comes
	// before the thread was spawned, needs no recovery here.
	const terminateWorker = (workerId: number) => {
		const thread = pool.get(workerId);
		if (!thread || thread.terminating) return;
		thread.terminating = true;
		thread.worker
			.terminate()
			.catch((error: unknown) => {
				logger().warn(
					{ workerId, error: describeError(error) },
					"failed to terminate actor worker thread",
				);
			})
			.finally(() => {
				thread.terminating = false;
			});
	};

	const { maxActorsPerThread } = config;
	const maxThreads = config.maxThreads ?? defaultMaxThreads();
	const initialThreads = Math.min(
		getNodeOs().availableParallelism(),
		maxThreads,
	);
	// A breakpoint pauses a thread's event loop, which would look like a stuck thread.
	const detectStuckThreads = !(await debuggerAttached());
	if (!detectStuckThreads) {
		logger().info(
			"a debugger is attached; stuck actor worker threads are not replaced",
		);
	}
	poolId = threads.startWorkerPool(
		initialThreads,
		maxThreads,
		maxActorsPerThread,
		detectStuckThreads,
		spawnWorker,
		terminateWorker,
	);
	logger().info(
		{ initialThreads, maxThreads, maxActorsPerThread, entrypoint },
		"started actor worker thread pool",
	);

	const closeThreads = async () => {
		closed = true;
		const exits = [...pool.values()].map((thread) => thread.exited);
		for (const workerId of pool.keys()) terminateWorker(workerId);
		let timer: ReturnType<typeof setTimeout> | undefined;
		const timedOut = await Promise.race([
			Promise.all(exits).then(() => false),
			new Promise<boolean>((resolve) => {
				timer = setTimeout(() => resolve(true), WORKER_EXIT_TIMEOUT_MS);
			}),
		]);
		clearTimeout(timer);
		if (timedOut) {
			// Shutdown goes on without these threads. Unref them so they cannot keep
			// the process alive.
			for (const { worker } of pool.values()) worker.unref();
			logger().warn(
				{ workerIds: [...pool.keys()] },
				"actor worker threads did not exit after terminate; continuing shutdown without them",
			);
		}
	};
	let closing: Promise<void> | undefined;
	return {
		hasReadyWorker() {
			for (const thread of pool.values()) {
				if (thread.ready && !thread.terminating) return true;
			}
			return false;
		},
		close: () => {
			closing ??= closeThreads();
			return closing;
		},
	};
}

/**
 * Memory per worker thread behind the default `maxThreads`. A thread loads its own copy of the
 * app. On Linux (Node 24, 2 vCPU / 4 GiB container), each extra thread with 8 agent actors
 * under load added about 54 to 65 MB of RSS.
 */
const THREAD_MEMORY_BUDGET_BYTES = 64 * 1024 * 1024;

/**
 * Caps the part of each thread's V8 heap that holds new objects, as three semi-spaces of 8 MiB.
 * V8 sizes it as if the thread had the process to itself: on Node 24 it grew to 64 MiB, and up to
 * 128 MiB, per thread, and 32 busy threads ran a 4 GiB container out of memory in 17 minutes. Node's
 * `--max-semi-space-size` flag overrides this.
 */
const MAX_YOUNG_GENERATION_MB = 24;

/** Spends half the memory limit on threads. */
function defaultMaxThreads(): number {
	const limit = processMemoryLimit(getNodeOs().totalmem());
	return Math.max(1, Math.floor(limit / 2 / THREAD_MEMORY_BUDGET_BYTES));
}

/**
 * The memory this process may use: the container limit when the runtime reports one below the
 * machine's memory, otherwise the machine's memory.
 */
function processMemoryLimit(machineBytes: number): number {
	const constrained = (
		process as { constrainedMemory?: () => number | undefined }
	).constrainedMemory?.();
	return constrained && constrained > 0 && constrained < machineBytes
		? constrained
		: machineBytes;
}

async function debuggerAttached(): Promise<boolean> {
	try {
		const inspector = await import("node:inspector");
		return inspector.url() !== undefined;
	} catch {
		return false;
	}
}

function resolveEntrypoint(entrypoint: string): string {
	if (getNodePath().isAbsolute(entrypoint)) {
		return getNodeUrl().pathToFileURL(entrypoint).href;
	}
	if (URL.canParse(entrypoint)) {
		const url = new URL(entrypoint);
		if (url.protocol === "file:") return url.href;
	}
	throw new Error(
		`workerThreads.entrypoint must be a file URL or an absolute path; got ${JSON.stringify(entrypoint)}`,
	);
}

function describeError(error: unknown): string {
	if (error instanceof Error) return `${error.name}: ${error.message}`;
	return String(error);
}
