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
import type { CoreRuntime, RegistryHandle } from "./runtime";

/** Set on `globalThis` inside every actor worker thread before it imports the entrypoint. */
export const WORKER_THREAD_MARKER = Symbol.for("rivetkit.workerThread");

/** Method a `Registry` exposes so a worker thread can attach it to the main thread's pool. */
export const ATTACH_WORKER_THREAD = Symbol.for(
	"rivetkit.registry.attachWorkerThread",
);

/** Data the main thread passes to every worker thread. */
export interface WorkerThreadData {
	poolId: string;
	workerId: number;
	entrypoint: string;
}

export interface WorkerThreadPool {
	/**
	 * Terminates every thread and waits for them to exit, for at most
	 * `WORKER_EXIT_TIMEOUT_MS`.
	 */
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

// Runs as an ES module inside each worker thread. It can import only builtins and absolute
// URLs, so it reaches RivetKit through the registry the entrypoint exports.
const BOOTSTRAP_SOURCE = `
import { parentPort, workerData } from "node:worker_threads";
globalThis[Symbol.for("rivetkit.workerThread")] = true;
const entrypoint = await import(workerData.entrypoint);
const registry = entrypoint.registry ?? entrypoint.default;
const attach = registry?.[Symbol.for("rivetkit.registry.attachWorkerThread")];
if (typeof attach !== "function") {
	throw new Error(
		\`workerThreads.entrypoint \${workerData.entrypoint} must export the RivetKit registry as "registry" or as the default export\`,
	);
}
await attach.call(registry, workerData);
// Keep the thread alive while it hosts actors. The main thread terminates it.
parentPort.on("message", () => {});
`;

export async function startWorkerThreadPool(
	runtime: CoreRuntime,
	registry: RegistryHandle,
	config: WorkerThreadsConfig,
): Promise<WorkerThreadPool> {
	if (!runtime.startWorkerPool || !runtime.workerStopped) {
		throw new Error(
			"workerThreads requires the native RivetKit runtime with worker thread support",
		);
	}
	const startWorkerPool = runtime.startWorkerPool.bind(runtime);
	const workerStopped = runtime.workerStopped.bind(runtime);
	// Loads the built-ins behind the `getNode*` helpers. It runs once per process, so
	// this is a no-op when registry setup already loaded them.
	importNodeDependencies();
	const { Worker } = await import("node:worker_threads");
	const { availableParallelism } = getNodeOs();
	const { isAbsolute } = getNodePath();
	const { pathToFileURL } = getNodeUrl();
	const entrypoint = resolveEntrypoint(
		config.entrypoint,
		isAbsolute,
		pathToFileURL,
	);
	const bootstrapUrl = new URL(
		`data:text/javascript,${encodeURIComponent(BOOTSTRAP_SOURCE)}`,
	);
	const workers = new Map<number, import("node:worker_threads").Worker>();
	const exited = new Set<Promise<void>>();
	let poolId: string | undefined;
	let closed = false;

	const spawnWorker = (workerId: number) => {
		if (closed || poolId === undefined) {
			workerStopped(registry, workerId, "the worker pool is closed");
			return;
		}
		const data: WorkerThreadData = { poolId, workerId, entrypoint };
		let worker: import("node:worker_threads").Worker;
		try {
			worker = new Worker(bootstrapUrl, {
				name: `rivetkit-actors-${workerId}`,
				workerData: data,
			});
		} catch (error) {
			workerStopped(registry, workerId, describeError(error));
			return;
		}
		workers.set(workerId, worker);

		let failure: string | undefined;
		worker.on("error", (error) => {
			failure = describeError(error);
			logger().error({ workerId, error }, "actor worker thread failed");
		});
		const exit = new Promise<void>((resolve) => {
			worker.once("exit", (code) => {
				workers.delete(workerId);
				exited.delete(exit);
				workerStopped(
					registry,
					workerId,
					failure ?? `worker thread exited with code ${code}`,
				);
				resolve();
			});
		});
		exited.add(exit);
	};

	// The thread's `exit` handler reports its end to the pool, so a failed terminate
	// needs no recovery here. Log it so the promise never rejects unhandled.
	const terminate = (
		workerId: number,
		worker: import("node:worker_threads").Worker,
	) => {
		worker.terminate().catch((error: unknown) => {
			logger().debug(
				{ workerId, error: describeError(error) },
				"failed to terminate actor worker thread",
			);
		});
	};

	const terminateWorker = (workerId: number) => {
		const worker = workers.get(workerId);
		if (worker) terminate(workerId, worker);
	};

	poolId = startWorkerPool(
		registry,
		config.actorsPerThread,
		config.maxThreads ?? availableParallelism(),
		spawnWorker,
		terminateWorker,
	);

	return {
		close: async () => {
			closed = true;
			const pending = [...exited];
			for (const [workerId, worker] of workers) {
				terminate(workerId, worker);
			}
			let timer: ReturnType<typeof setTimeout> | undefined;
			const timedOut = await Promise.race([
				Promise.all(pending).then(() => false),
				new Promise<boolean>((resolve) => {
					timer = setTimeout(
						() => resolve(true),
						WORKER_EXIT_TIMEOUT_MS,
					);
				}),
			]);
			clearTimeout(timer);
			if (timedOut) {
				// Shutdown goes on without these threads. Unref them so they cannot keep
				// the process alive.
				for (const worker of workers.values()) worker.unref();
				logger().warn(
					{ workerIds: [...workers.keys()] },
					"actor worker threads did not exit after terminate; continuing shutdown without them",
				);
			}
		},
	};
}

function resolveEntrypoint(
	entrypoint: string,
	isAbsolute: (path: string) => boolean,
	pathToFileURL: (path: string) => URL,
): string {
	if (isAbsolute(entrypoint)) return pathToFileURL(entrypoint).href;
	try {
		return new URL(entrypoint).href;
	} catch {
		throw new Error(
			`workerThreads.entrypoint must be a file URL or an absolute path; got ${JSON.stringify(entrypoint)}`,
		);
	}
}

function describeError(error: unknown): string {
	if (error instanceof Error) return `${error.name}: ${error.message}`;
	return String(error);
}
