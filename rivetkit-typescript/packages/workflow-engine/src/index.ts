import type { Logger } from "pino";

// Types

// Context
export {
	DEFAULT_LOOP_HISTORY_PRUNE_INTERVAL,
	DEFAULT_MAX_RETRIES,
	DEFAULT_RETRY_BACKOFF_BASE,
	DEFAULT_RETRY_BACKOFF_MAX,
	DEFAULT_STEP_TIMEOUT,
	WorkflowContextImpl,
} from "./context.js";
// Driver
export type {
	EngineDriver,
	KVEntry,
	KVWrite,
	WorkflowOutcome,
	WorkflowSpan,
	WorkflowStepOutcome,
	WorkflowStepSpan,
	WorkflowTelemetryDriver,
} from "./driver.js";
export { extractErrorInfo } from "./error-utils.js";
// Errors
export {
	CancelledError,
	CriticalError,
	EntryInProgressError,
	EvictedError,
	HistoryDivergedError,
	JoinError,
	MessageWaitError,
	RaceError,
	RollbackCheckpointError,
	RollbackError,
	SleepError,
	StepExhaustedError,
	StepFailedError,
	WorkflowReplayError,
} from "./errors.js";

// Location utilities
export {
	appendLoopIteration,
	appendName,
	emptyLocation,
	isLocationPrefix,
	isLoopIterationMarker,
	locationsEqual,
	locationToKey,
	parentLocation,
	registerName,
	resolveName,
} from "./location.js";

// Storage utilities
export {
	createEntry,
	createHistorySnapshot,
	createStorage,
	deleteEntriesWithPrefix,
	flush,
	generateId,
	getEntry,
	getOrCreateMetadata,
	loadMetadata,
	loadStorage,
	setEntry,
} from "./storage.js";
export type {
	BranchConfig,
	BranchOutput,
	BranchStatus,
	BranchStatusType,
	Entry,
	EntryKind,
	EntryKindType,
	EntryMetadata,
	EntryStatus,
	History,
	JoinEntry,
	Location,
	LoopConfig,
	LoopEntry,
	LoopIterationMarker,
	LoopResult,
	Message,
	MessageEntry,
	NameIndex,
	PathSegment,
	RaceEntry,
	RemovedEntry,
	RollbackCheckpointEntry,
	RollbackContextInterface,
	RunWorkflowOptions,
	SleepEntry,
	SleepState,
	StepConfig,
	StepEntry,
	Storage,
	TryBlockCatchKind,
	TryBlockConfig,
	TryBlockFailure,
	TryBlockResult,
	TryStepCatchKind,
	TryStepConfig,
	TryStepFailure,
	TryStepResult,
	WorkflowContextInterface,
	WorkflowEntryMetadataSnapshot,
	WorkflowError,
	WorkflowErrorEvent,
	WorkflowErrorHandler,
	WorkflowFunction,
	WorkflowHandle,
	WorkflowHistoryEntry,
	WorkflowHistorySnapshot,
	WorkflowMessageDriver,
	WorkflowQueue,
	WorkflowQueueMessage,
	WorkflowQueueNextBatchOptions,
	WorkflowQueueNextOptions,
	WorkflowResult,
	WorkflowRollbackErrorEvent,
	WorkflowRunErrorEvent,
	WorkflowRunMode,
	WorkflowState,
	WorkflowStepErrorEvent,
} from "./types.js";

// Loop result helpers
export const Loop = {
	continue: <S>(state: S): { continue: true; state: S } => ({
		continue: true,
		state,
	}),
	break: <T>(value: T): { break: true; value: T } => ({
		break: true,
		value,
	}),
};

import {
	deserializeEntryMetadata,
	deserializeWorkflowInput,
	deserializeWorkflowOutput,
	deserializeWorkflowState,
	serializeEntryMetadata,
	serializeWorkflowInput,
	serializeWorkflowState,
} from "../schemas/serde.js";
import { type RollbackAction, WorkflowContextImpl } from "./context.js";
// Main workflow runner
import type { EngineDriver, WorkflowOutcome, WorkflowSpan } from "./driver.js";
import {
	extractErrorInfo,
	getErrorEventTag,
	isErrorReported,
	markErrorReported,
} from "./error-utils.js";
import {
	CriticalError,
	EvictedError,
	MessageWaitError,
	RollbackCheckpointError,
	RollbackError,
	RollbackStopError,
	SleepError,
	StepExhaustedError,
	StepFailedError,
	WorkflowReplayError,
} from "./errors.js";
import {
	buildEntryMetadataKey,
	buildEntryMetadataPrefix,
	buildHistoryKey,
	buildWorkflowErrorKey,
	buildWorkflowInputKey,
	buildWorkflowOutputKey,
	buildWorkflowStateKey,
} from "./keys.js";
import { isLocationPrefix, isLoopIterationMarker } from "./location.js";
import { replayFailedStep } from "./replay-failed-step.js";
import {
	createHistorySnapshot,
	flush,
	generateId,
	loadMetadata,
	loadStorage,
} from "./storage.js";
import type {
	Entry,
	EntryMetadata,
	Location,
	RollbackContextInterface,
	RunWorkflowOptions,
	Storage,
	WorkflowErrorEvent,
	WorkflowFunction,
	WorkflowHandle,
	WorkflowHistorySnapshot,
	WorkflowMessageDriver,
	WorkflowResult,
	WorkflowRunMode,
	WorkflowState,
} from "./types.js";
import { setLongTimeout } from "./utils.js";

/**
 * Run a workflow and return a handle for managing it.
 *
 * The workflow starts executing immediately. Use the returned handle to:
 * - `handle.result` - Await workflow completion (or yield in `yield` mode)
 * - `handle.message()` - Send messages to the workflow
 * - `handle.wake()` - Wake the workflow early
 * - `handle.evict()` - Request graceful shutdown
 * - `handle.getOutput()` / `handle.getState()` - Query status
 */
interface LiveRuntime {
	sleepWaiter?: () => void;
	isSleeping: boolean;
}

type HistoryNotifier = (() => void) | undefined;

type ReplayEntryRecord = {
	key: string;
	entry: Entry;
	metadata: EntryMetadata | undefined;
	createdAt: number;
};

function createLiveRuntime(): LiveRuntime {
	return {
		isSleeping: false,
	};
}

function createEvictionWait(signal: AbortSignal): {
	promise: Promise<never>;
	cleanup: () => void;
} {
	if (signal.aborted) {
		return {
			promise: Promise.reject(new EvictedError()),
			cleanup: () => {},
		};
	}

	let onAbort: (() => void) | undefined;
	const promise = new Promise<never>((_, reject) => {
		onAbort = () => {
			reject(new EvictedError());
		};
		signal.addEventListener("abort", onAbort, { once: true });
	});

	return {
		promise,
		cleanup: () => {
			if (onAbort) {
				signal.removeEventListener("abort", onAbort);
			}
		},
	};
}

function createRollbackContext(
	workflowId: string,
	abortController: AbortController,
): RollbackContextInterface {
	return {
		workflowId,
		abortSignal: abortController.signal,
		isEvicted: () => abortController.signal.aborted,
	};
}

async function awaitWithEviction<T>(
	promise: Promise<T>,
	abortSignal: AbortSignal,
): Promise<T> {
	const { promise: evictionPromise, cleanup } =
		createEvictionWait(abortSignal);
	try {
		return await Promise.race([promise, evictionPromise]);
	} finally {
		cleanup();
	}
}

async function executeRollback<TInput, TOutput>(
	workflowId: string,
	workflowFn: WorkflowFunction<TInput, TOutput>,
	input: TInput,
	driver: EngineDriver,
	messageDriver: WorkflowMessageDriver,
	abortController: AbortController,
	storage: Storage,
	historyNotifier?: HistoryNotifier,
	onError?: RunWorkflowOptions["onError"],
	logger?: Logger,
	runSpan?: WorkflowSpan,
): Promise<void> {
	const rollbackActions: RollbackAction[] = [];
	const ctx = new WorkflowContextImpl(
		workflowId,
		storage,
		driver,
		messageDriver,
		undefined,
		abortController,
		"rollback",
		rollbackActions,
		false,
		historyNotifier,
		onError,
		logger,
		undefined,
		runSpan,
	);

	try {
		await workflowFn(ctx, input);
	} catch (error) {
		if (error instanceof EvictedError) {
			throw error;
		}
		if (error instanceof RollbackStopError) {
			// Stop replay once we hit incomplete history during rollback.
		} else {
			// Ignore workflow errors during rollback replay.
		}
	}

	if (rollbackActions.length === 0) {
		return;
	}

	const rollbackContext = createRollbackContext(workflowId, abortController);

	for (let i = rollbackActions.length - 1; i >= 0; i--) {
		if (abortController.signal.aborted) {
			throw new EvictedError();
		}

		const action = rollbackActions[i];
		const metadata = await loadMetadata(storage, driver, action.entryId);
		if (metadata.rollbackCompletedAt !== undefined) {
			continue;
		}

		let rollbackEvent: WorkflowErrorEvent | undefined;
		try {
			await awaitWithEviction(
				action.rollback(rollbackContext, action.output),
				abortController.signal,
			);
			metadata.rollbackCompletedAt = Date.now();
			metadata.rollbackError = undefined;
		} catch (error) {
			if (error instanceof EvictedError) {
				throw error;
			}
			metadata.rollbackError =
				error instanceof Error ? error.message : String(error);
			if (onError) {
				rollbackEvent = {
					rollback: {
						workflowId,
						stepName: action.name,
						error: extractErrorInfo(error),
					},
				};
			}
			if (error instanceof Error) {
				markErrorReported(error);
			}
			throw error;
		} finally {
			metadata.dirty = true;
			await flush(storage, driver, historyNotifier);
			if (rollbackEvent && onError) {
				await notifyError(onError, logger, rollbackEvent);
			}
		}
	}
}

async function notifyError(
	onError: NonNullable<RunWorkflowOptions["onError"]>,
	logger: Logger | undefined,
	event: WorkflowErrorEvent,
): Promise<void> {
	try {
		await onError(event);
	} catch (error) {
		logger?.warn({
			msg: "workflow error hook failed",
			hookEventType: getErrorEventTag(event),
			error: extractErrorInfo(error),
		});
	}
}

async function setSleepState<TOutput>(
	storage: Storage,
	driver: EngineDriver,
	workflowId: string,
	deadline: number,
	messageNames?: string[],
	historyNotifier?: HistoryNotifier,
): Promise<WorkflowResult<TOutput>> {
	storage.state = "sleeping";
	await flush(storage, driver, historyNotifier);
	await driver.setAlarm(workflowId, deadline);

	return {
		state: "sleeping",
		sleepUntil: deadline,
		waitingForMessages: messageNames,
	};
}

async function setMessageWaitState<TOutput>(
	storage: Storage,
	driver: EngineDriver,
	messageNames: string[],
	historyNotifier?: HistoryNotifier,
): Promise<WorkflowResult<TOutput>> {
	storage.state = "sleeping";
	await flush(storage, driver, historyNotifier);

	return { state: "sleeping", waitingForMessages: messageNames };
}

async function setEvictedState<TOutput>(
	storage: Storage,
	driver: EngineDriver,
	historyNotifier?: HistoryNotifier,
): Promise<WorkflowResult<TOutput>> {
	await flush(storage, driver, historyNotifier);
	return { state: storage.state };
}

async function setRetryState<TOutput>(
	storage: Storage,
	driver: EngineDriver,
	workflowId: string,
	retryAt: number,
	historyNotifier?: HistoryNotifier,
): Promise<WorkflowResult<TOutput>> {
	storage.state = "sleeping";
	await flush(storage, driver, historyNotifier);

	await driver.setAlarm(workflowId, retryAt);

	return { state: "sleeping", sleepUntil: retryAt };
}

async function setFailedState(
	storage: Storage,
	driver: EngineDriver,
	error: unknown,
	historyNotifier?: HistoryNotifier,
): Promise<void> {
	storage.state = "failed";
	storage.error = extractErrorInfo(error);
	await flush(storage, driver, historyNotifier);
}

async function waitForSleep(
	runtime: LiveRuntime,
	deadline: number,
	abortSignal: AbortSignal,
): Promise<void> {
	while (true) {
		const remaining = deadline - Date.now();
		if (remaining <= 0) {
			return;
		}

		let timeoutHandle: ReturnType<typeof setLongTimeout> | undefined;
		const timeoutPromise = new Promise<void>((resolve) => {
			timeoutHandle = setLongTimeout(resolve, remaining);
		});

		const wakePromise = new Promise<void>((resolve) => {
			runtime.sleepWaiter = resolve;
		});
		runtime.isSleeping = true;

		try {
			await awaitWithEviction(
				Promise.race([timeoutPromise, wakePromise]),
				abortSignal,
			);
		} finally {
			runtime.isSleeping = false;
			runtime.sleepWaiter = undefined;
			timeoutHandle?.abort();
		}

		if (abortSignal.aborted) {
			throw new EvictedError();
		}

		if (Date.now() >= deadline) {
			return;
		}
	}
}

async function executeLiveWorkflow<TInput, TOutput>(
	workflowId: string,
	workflowFn: WorkflowFunction<TInput, TOutput>,
	input: TInput,
	driver: EngineDriver,
	messageDriver: WorkflowMessageDriver,
	abortController: AbortController,
	runtime: LiveRuntime,
	onHistoryUpdated?: (history: WorkflowHistorySnapshot) => void,
	onError?: RunWorkflowOptions["onError"],
	logger?: Logger,
): Promise<WorkflowResult<TOutput>> {
	let lastResult: WorkflowResult<TOutput> | undefined;

	while (true) {
		const result = await traceRun(driver, (runSpan) =>
			executeWorkflow(
				workflowId,
				workflowFn,
				input,
				driver,
				messageDriver,
				abortController,
				onHistoryUpdated,
				onError,
				logger,
				runSpan,
			),
		);
		lastResult = result;

		if (result.state !== "sleeping") {
			return result;
		}

		const hasMessages = result.waitingForMessages !== undefined;
		const hasDeadline = result.sleepUntil !== undefined;

		if (hasMessages && hasDeadline) {
			// Wait for EITHER a message OR the deadline (for queue.next timeout).
			// Scope both waiters to a per-iteration controller chained to the run
			// signal so that whichever loses the race is cancelled immediately.
			// Otherwise the loser (a message waiter or an armed sleep timer) stays
			// registered on the long-lived run signal and leaks once per cycle.
			const iterationAbort = new AbortController();
			const onRunAbort = () => iterationAbort.abort();
			if (abortController.signal.aborted) {
				iterationAbort.abort();
			} else {
				abortController.signal.addEventListener("abort", onRunAbort, {
					once: true,
				});
			}
			const messagePromise = awaitWithEviction(
				driver.waitForMessages(
					result.waitingForMessages!,
					iterationAbort.signal,
				),
				iterationAbort.signal,
			);
			const sleepPromise = waitForSleep(
				runtime,
				result.sleepUntil!,
				iterationAbort.signal,
			);
			// Swallow the loser's rejection once it is aborted below so it does
			// not surface as an unhandled rejection.
			messagePromise.catch(() => {});
			sleepPromise.catch(() => {});
			try {
				await Promise.race([messagePromise, sleepPromise]);
			} catch (error) {
				if (error instanceof EvictedError) {
					return lastResult;
				}
				throw error;
			} finally {
				iterationAbort.abort();
				abortController.signal.removeEventListener("abort", onRunAbort);
			}
			continue;
		}

		if (hasMessages) {
			try {
				await awaitWithEviction(
					driver.waitForMessages(
						result.waitingForMessages!,
						abortController.signal,
					),
					abortController.signal,
				);
			} catch (error) {
				if (error instanceof EvictedError) {
					return lastResult;
				}
				throw error;
			}
			continue;
		}

		if (hasDeadline) {
			try {
				await waitForSleep(
					runtime,
					result.sleepUntil!,
					abortController.signal,
				);
			} catch (error) {
				if (error instanceof EvictedError) {
					return lastResult;
				}
				throw error;
			}
			continue;
		}

		return result;
	}
}

export function runWorkflow<TInput, TOutput>(
	workflowId: string,
	workflowFn: WorkflowFunction<TInput, TOutput>,
	input: TInput,
	driver: EngineDriver,
	options: RunWorkflowOptions = {},
): WorkflowHandle<TOutput> {
	const messageDriver = driver.messageDriver;
	const abortController = new AbortController();
	const mode: WorkflowRunMode = options.mode ?? "yield";
	const liveRuntime = mode === "live" ? createLiveRuntime() : undefined;

	const logger = options.logger;

	const resultPromise =
		mode === "live" && liveRuntime
			? executeLiveWorkflow(
					workflowId,
					workflowFn,
					input,
					driver,
					messageDriver,
					abortController,
					liveRuntime,
					options.onHistoryUpdated,
					options.onError,
					logger,
				)
			: traceRun(driver, (runSpan) =>
					executeWorkflow(
						workflowId,
						workflowFn,
						input,
						driver,
						messageDriver,
						abortController,
						options.onHistoryUpdated,
						options.onError,
						logger,
						runSpan,
					),
				);

	return {
		workflowId,
		result: resultPromise,

		async message(name: string, data: unknown): Promise<void> {
			const messageId = generateId();
			await messageDriver.addMessage({
				id: messageId,
				name,
				data,
				sentAt: Date.now(),
			});
		},

		async wake(): Promise<void> {
			if (liveRuntime) {
				if (liveRuntime.isSleeping && liveRuntime.sleepWaiter) {
					liveRuntime.sleepWaiter();
				}
				return;
			}
			await driver.setAlarm(workflowId, Date.now());
		},

		async recover(): Promise<void> {
			const stateValue = await driver.get(buildWorkflowStateKey());
			const state = stateValue
				? deserializeWorkflowState(stateValue)
				: "pending";

			if (state !== "failed") {
				return;
			}

			const metadataEntries = await driver.list(
				buildEntryMetadataPrefix(),
			);
			const writes: { key: Uint8Array; value: Uint8Array }[] = [];

			for (const entry of metadataEntries) {
				const metadata = deserializeEntryMetadata(entry.value);
				if (
					metadata.status !== "failed" &&
					metadata.status !== "exhausted"
				) {
					continue;
				}

				metadata.status = "pending";
				metadata.attempts = 0;
				metadata.lastAttemptAt = 0;
				metadata.error = undefined;
				metadata.dirty = false;

				writes.push({
					key: entry.key,
					value: serializeEntryMetadata(metadata),
				});
			}

			if (writes.length > 0) {
				await driver.batch(writes);
			}

			await driver.delete(buildWorkflowErrorKey());
			await driver.set(
				buildWorkflowStateKey(),
				serializeWorkflowState("sleeping"),
			);

			if (liveRuntime) {
				if (liveRuntime.isSleeping && liveRuntime.sleepWaiter) {
					liveRuntime.sleepWaiter();
				}
				return;
			}

			await driver.setAlarm(workflowId, Date.now());
		},

		evict(): void {
			abortController.abort(new EvictedError());
		},

		async cancel(): Promise<void> {
			abortController.abort(new EvictedError());

			await driver.set(
				buildWorkflowStateKey(),
				serializeWorkflowState("cancelled"),
			);

			await driver.clearAlarm(workflowId);
		},

		async getOutput(): Promise<TOutput | undefined> {
			const value = await driver.get(buildWorkflowOutputKey());
			if (!value) {
				return undefined;
			}
			return deserializeWorkflowOutput<TOutput>(value);
		},

		async getState(): Promise<WorkflowState> {
			const value = await driver.get(buildWorkflowStateKey());
			if (!value) {
				return "pending";
			}
			return deserializeWorkflowState(value);
		},
	};
}

/**
 * Replay a workflow from a step and schedule it to run again immediately.
 *
 * A failed step in a failed workflow reruns in place, keeping completed work,
 * consumed messages, and loop checkpoints. A completed step removes it and
 * every later workflow entry. Omitting `entryId` replays the workflow from the
 * beginning. The host must exclude workflow execution until this returns.
 */
export async function replayWorkflowFromStep(
	workflowId: string,
	driver: EngineDriver,
	entryId?: string,
	options?: {
		scheduleAlarm?: boolean;
	},
): Promise<WorkflowHistorySnapshot> {
	const storage = await loadStorage(driver);
	const failedTarget =
		storage.state === "failed" && entryId !== undefined
			? findIncompleteStep(storage, entryId)
			: undefined;
	if (failedTarget) {
		const history = await replayFailedStep(driver, storage, failedTarget);
		if (options?.scheduleAlarm ?? true) {
			await driver.setAlarm(workflowId, Date.now());
		}
		return history;
	}
	const rawEntries = Array.from(storage.history.entries.entries()).map(
		([key, entry]) => {
			const metadata = storage.entryMetadata.get(entry.id);
			return {
				key,
				entry,
				metadata,
				createdAt: metadata?.createdAt,
			};
		},
	);

	// Legacy histories written before non-step/non-loop entries persisted
	// metadata may omit metadata on join/race/sleep/message/checkpoint/etc.
	// First derive container timestamps from their earliest persisted descendant.
	for (const record of rawEntries) {
		if (
			record.createdAt !== undefined ||
			!isReplayBoundaryKind(record.entry.kind.type)
		) {
			continue;
		}
		for (const other of rawEntries) {
			if (
				other.metadata !== undefined &&
				other.entry.location.length > record.entry.location.length &&
				isLocationPrefix(record.entry.location, other.entry.location)
			) {
				record.createdAt =
					record.createdAt === undefined
						? other.metadata.createdAt
						: Math.min(record.createdAt, other.metadata.createdAt);
			}
		}
	}

	// For any remaining legacy entry without a timestamp (e.g. sleep, message,
	// rollback_checkpoint, version_check, removed, or a step-less join/race),
	// interpolate its timestamp from the nearest timestamped entries in
	// location/NameIndex order.
	const timestampedByLocation = rawEntries
		.filter(
			(
				record,
			): record is typeof record & {
				createdAt: number;
			} => record.createdAt !== undefined,
		)
		.sort((a, b) => compareLocations(a.entry.location, b.entry.location));

	const entries: ReplayEntryRecord[] = rawEntries.map(
		({ key, entry, metadata, createdAt }) => {
			let resolvedCreatedAt = createdAt;
			if (resolvedCreatedAt === undefined) {
				let prev: { createdAt: number } | undefined;
				let next: { createdAt: number } | undefined;
				for (const candidate of timestampedByLocation) {
					const cmp = compareLocations(
						candidate.entry.location,
						entry.location,
					);
					if (cmp < 0) {
						prev = candidate;
					} else if (cmp > 0) {
						next = candidate;
						break;
					}
				}
				if (prev !== undefined && next !== undefined) {
					resolvedCreatedAt =
						prev.createdAt < next.createdAt
							? (prev.createdAt + next.createdAt) / 2
							: prev.createdAt;
				} else if (prev !== undefined) {
					resolvedCreatedAt = prev.createdAt + 1;
				} else if (next !== undefined) {
					resolvedCreatedAt = next.createdAt - 1;
				} else {
					resolvedCreatedAt = 0;
				}
			}
			return {
				key,
				entry,
				metadata,
				createdAt: resolvedCreatedAt,
			};
		},
	);
	const ordered = [...entries].sort((a, b) => {
		if (a.createdAt !== b.createdAt) {
			return a.createdAt - b.createdAt;
		}
		const locCmp = compareLocations(a.entry.location, b.entry.location);
		if (locCmp !== 0) {
			return locCmp;
		}
		return a.key.localeCompare(b.key);
	});

	let entriesToDelete = ordered;
	if (entryId !== undefined) {
		const target = entries.find(({ entry }) => entry.id === entryId);
		if (!target) {
			throw new WorkflowReplayError(
				`Workflow step not found: ${entryId}`,
			);
		}
		if (target.entry.kind.type !== "step") {
			throw new WorkflowReplayError(
				"Workflow replay target must be a step",
			);
		}

		const replayBoundary = findReplayBoundaryEntry(entries, target);
		const targetIndex = ordered.findIndex(
			({ entry }) => entry.id === replayBoundary.entry.id,
		);
		const sliced = ordered.slice(targetIndex);
		const deleteSet = new Set(sliced);
		for (const candidate of sliced) {
			if (!isReplayBoundaryKind(candidate.entry.kind.type)) {
				continue;
			}
			for (const record of entries) {
				if (
					isLocationPrefix(
						candidate.entry.location,
						record.entry.location,
					)
				) {
					deleteSet.add(record);
				}
			}
		}
		entriesToDelete = Array.from(deleteSet);
	}

	const entryIdsToDelete = new Set(
		entriesToDelete.map(({ entry }) => entry.id),
	);
	if (
		entries.some(
			({ entry, metadata }) =>
				metadata?.status === "running" &&
				!entryIdsToDelete.has(entry.id),
		)
	) {
		throw new Error(
			"Cannot replay a workflow while a step is currently running",
		);
	}

	await Promise.all(
		entriesToDelete.flatMap(({ entry }) => [
			driver.delete(buildHistoryKey(entry.location)),
			driver.delete(buildEntryMetadataKey(entry.id)),
		]),
	);

	for (const { key, entry } of entriesToDelete) {
		storage.history.entries.delete(key);
		storage.entryMetadata.delete(entry.id);
	}

	storage.output = undefined;
	storage.flushedOutput = undefined;
	storage.error = undefined;
	storage.flushedError = undefined;
	storage.state = "sleeping";
	storage.flushedState = "sleeping";

	await Promise.all([
		driver.delete(buildWorkflowOutputKey()),
		driver.delete(buildWorkflowErrorKey()),
		driver.set(buildWorkflowStateKey(), serializeWorkflowState("sleeping")),
	]);
	if (options?.scheduleAlarm ?? true) {
		await driver.setAlarm(workflowId, Date.now());
	}

	return createHistorySnapshot(storage);
}

// A failed workflow's step that never completed must rerun in place. Rewinding
// it by timestamp could delete consumed messages and loop progress.
function findIncompleteStep(
	storage: Storage,
	entryId: string,
): Entry | undefined {
	for (const entry of storage.history.entries.values()) {
		if (entry.id !== entryId || entry.kind.type !== "step") continue;
		const completed =
			storage.entryMetadata.get(entry.id)?.status === "completed" ||
			entry.kind.data.output !== undefined;
		return completed ? undefined : entry;
	}
	return undefined;
}

function isReplayBoundaryKind(type: Entry["kind"]["type"]): boolean {
	return type === "loop" || type === "join" || type === "race";
}

function compareLocations(a: Location, b: Location): number {
	const minLen = Math.min(a.length, b.length);
	for (let i = 0; i < minLen; i++) {
		const segA = a[i];
		const segB = b[i];
		const aIsLoop = isLoopIterationMarker(segA);
		const bIsLoop = isLoopIterationMarker(segB);
		if (!aIsLoop && !bIsLoop) {
			if (segA !== segB) {
				return segA - segB;
			}
		} else if (aIsLoop && bIsLoop) {
			if (segA.loop !== segB.loop) {
				return segA.loop - segB.loop;
			}
			if (segA.iteration !== segB.iteration) {
				return segA.iteration - segB.iteration;
			}
		} else {
			const idxA = aIsLoop ? segA.loop : segA;
			const idxB = bIsLoop ? segB.loop : segB;
			if (idxA !== idxB) {
				return idxA - idxB;
			}
			return aIsLoop ? 1 : -1;
		}
	}
	return a.length - b.length;
}

function findReplayBoundaryEntry(
	entries: ReplayEntryRecord[],
	target: ReplayEntryRecord,
): ReplayEntryRecord {
	let boundary = target;

	for (const candidate of entries) {
		if (!isReplayBoundaryKind(candidate.entry.kind.type)) {
			continue;
		}
		if (
			candidate.entry.location.length >= target.entry.location.length ||
			!isLocationPrefix(candidate.entry.location, target.entry.location)
		) {
			continue;
		}
		if (candidate.entry.location.length < boundary.entry.location.length) {
			boundary = candidate;
		}
	}

	return boundary;
}

function runOutcomeFromState(state: WorkflowState): WorkflowOutcome {
	switch (state) {
		case "completed":
			return "completed";
		case "sleeping":
			return "sleeping";
		case "failed":
			return "failed";
		case "cancelled":
			return "cancelled";
		case "pending":
		case "running":
		case "rolling_back":
			return "evicted";
	}
}

/** Internal: Report one workflow run to the driver's telemetry, when it has any. */
async function traceRun<TOutput>(
	driver: EngineDriver,
	run: (span?: WorkflowSpan) => Promise<WorkflowResult<TOutput>>,
): Promise<WorkflowResult<TOutput>> {
	if (!driver.telemetry) {
		return await run();
	}

	const span = await driver.telemetry.startSpan();
	let outcome: WorkflowOutcome = "failed";
	try {
		const result = await span.run(() => run(span));
		outcome = runOutcomeFromState(result.state);
		return result;
	} catch (error) {
		// A run throws EvictedError only when the workflow was already cancelled.
		if (error instanceof EvictedError) {
			outcome = "cancelled";
		}
		throw error;
	} finally {
		await span.finish(outcome);
	}
}

/**
 * Internal: Execute the workflow and return the result.
 */
async function executeWorkflow<TInput, TOutput>(
	workflowId: string,
	workflowFn: WorkflowFunction<TInput, TOutput>,
	input: TInput,
	driver: EngineDriver,
	messageDriver: WorkflowMessageDriver,
	abortController: AbortController,
	onHistoryUpdated?: (history: WorkflowHistorySnapshot) => void,
	onError?: RunWorkflowOptions["onError"],
	logger?: Logger,
	runSpan?: WorkflowSpan,
): Promise<WorkflowResult<TOutput>> {
	const storage = await loadStorage(driver);
	const historyNotifier: HistoryNotifier = onHistoryUpdated
		? () => onHistoryUpdated(createHistorySnapshot(storage))
		: undefined;
	if (historyNotifier) {
		historyNotifier();
	}

	if (logger) {
		const entryKeys = Array.from(storage.history.entries.keys());
		logger.debug({
			msg: "loaded workflow storage",
			state: storage.state,
			entryCount: entryKeys.length,
			entries: entryKeys.slice(0, 10),
			nameRegistry: storage.nameRegistry,
		});
	}

	// Check if workflow was cancelled
	if (storage.state === "cancelled") {
		throw new EvictedError();
	}

	// Input persistence: store on first run, use stored input on resume
	const storedInputBytes = await driver.get(buildWorkflowInputKey());
	let effectiveInput: TInput;

	if (storedInputBytes) {
		// Resume: use stored input for deterministic replay
		effectiveInput = deserializeWorkflowInput<TInput>(storedInputBytes);
	} else {
		// First run: store the input
		effectiveInput = input;
		await driver.set(
			buildWorkflowInputKey(),
			serializeWorkflowInput(input),
		);
	}

	if (storage.state === "rolling_back") {
		try {
			await executeRollback(
				workflowId,
				workflowFn,
				effectiveInput,
				driver,
				messageDriver,
				abortController,
				storage,
				historyNotifier,
				onError,
				logger,
				runSpan,
			);
		} catch (error) {
			if (error instanceof EvictedError) {
				return { state: storage.state };
			}
			throw error;
		}

		storage.state = "failed";
		await flush(storage, driver, historyNotifier);

		const storedError = storage.error
			? new Error(storage.error.message)
			: new Error("Workflow failed");
		if (storage.error?.name) {
			storedError.name = storage.error.name;
		}
		throw storedError;
	}

	const ctx = new WorkflowContextImpl(
		workflowId,
		storage,
		driver,
		messageDriver,
		undefined,
		abortController,
		"forward",
		undefined,
		false,
		historyNotifier,
		onError,
		logger,
		undefined,
		runSpan,
	);

	storage.state = "running";

	try {
		const output = await workflowFn(ctx, effectiveInput);

		storage.state = "completed";
		storage.output = output;
		await flush(storage, driver, historyNotifier);
		await driver.clearAlarm(workflowId);

		return { state: "completed", output };
	} catch (error) {
		if (error instanceof SleepError) {
			return await setSleepState(
				storage,
				driver,
				workflowId,
				error.deadline,
				error.messageNames,
				historyNotifier,
			);
		}

		if (error instanceof MessageWaitError) {
			return await setMessageWaitState(
				storage,
				driver,
				error.messageNames,
				historyNotifier,
			);
		}

		if (error instanceof EvictedError) {
			return await setEvictedState(storage, driver, historyNotifier);
		}

		if (error instanceof StepFailedError) {
			return await setRetryState(
				storage,
				driver,
				workflowId,
				error.retryAt,
				historyNotifier,
			);
		}

		if (error instanceof RollbackCheckpointError) {
			await setFailedState(storage, driver, error, historyNotifier);
			if (onError && !isErrorReported(error)) {
				await notifyError(onError, logger, {
					workflow: {
						workflowId,
						error: extractErrorInfo(error),
					},
				});
			}
			throw error;
		}

		// Unrecoverable error
		storage.error = extractErrorInfo(error);
		storage.state = "rolling_back";
		await flush(storage, driver, historyNotifier);

		try {
			await executeRollback(
				workflowId,
				workflowFn,
				effectiveInput,
				driver,
				messageDriver,
				abortController,
				storage,
				historyNotifier,
				onError,
				logger,
				runSpan,
			);
		} catch (rollbackError) {
			if (rollbackError instanceof EvictedError) {
				return { state: storage.state };
			}
			throw rollbackError;
		}

		storage.state = "failed";
		await flush(storage, driver, historyNotifier);
		if (onError && !isErrorReported(error)) {
			await notifyError(onError, logger, {
				workflow: {
					workflowId,
					error: extractErrorInfo(error),
				},
			});
			if (
				error instanceof CriticalError ||
				error instanceof RollbackError ||
				error instanceof StepExhaustedError
			) {
				markErrorReported(error);
			}
		}

		throw error;
	}
}
