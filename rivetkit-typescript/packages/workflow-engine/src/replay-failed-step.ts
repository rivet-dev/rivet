import {
	serializeEntry,
	serializeEntryMetadata,
	serializeWorkflowState,
} from "../schemas/serde.js";
import type { EngineDriver, KVWrite } from "./driver.js";
import { WorkflowReplayError } from "./errors.js";
import {
	buildEntryMetadataKey,
	buildHistoryKey,
	buildWorkflowErrorKey,
	buildWorkflowOutputKey,
	buildWorkflowStateKey,
} from "./keys.js";
import { isLocationPrefix } from "./location.js";
import { createHistorySnapshot, loadMetadata } from "./storage.js";
import type {
	Entry,
	PathSegment,
	Storage,
	WorkflowHistorySnapshot,
} from "./types.js";

/**
 * Reruns a failed step of a failed workflow in place. Completed work, consumed
 * messages, and loop checkpoints stay. The loops and branches that contain the
 * step reopen so the workflow resumes at that step. Nothing ran after the
 * failure on the step's path, so this needs no ordering between history
 * entries.
 *
 * The host must exclude workflow execution until this returns.
 */
export async function replayFailedStep(
	driver: EngineDriver,
	storage: Storage,
	target: Entry,
): Promise<WorkflowHistorySnapshot> {
	if (!driver.commitReplay) {
		throw new WorkflowReplayError(
			"Replaying a failed step requires atomic workflow storage",
		);
	}
	for (const metadata of storage.entryMetadata.values()) {
		if (
			metadata.rollbackCompletedAt !== undefined ||
			metadata.rollbackError !== undefined
		) {
			throw new WorkflowReplayError(
				"Cannot replay a failed step after the workflow rolled back its effects",
			);
		}
	}

	const status = storage.entryMetadata.get(target.id)?.status;
	if (status !== "failed" && status !== "exhausted") {
		throw new WorkflowReplayError(
			"Cannot replay a step whose failure was not saved",
		);
	}
	if (!failureEndedPath(storage, target)) {
		throw new WorkflowReplayError(
			"Cannot replay a step whose failure did not fail the workflow",
		);
	}

	const writes: KVWrite[] = [];
	for (const ancestor of storage.history.entries.values()) {
		if (
			ancestor.location.length >= target.location.length ||
			!isLocationPrefix(ancestor.location, target.location)
		) {
			continue;
		}
		const segment: PathSegment | undefined =
			target.location[ancestor.location.length];
		switch (ancestor.kind.type) {
			case "loop": {
				const metadata = await loadMetadata(storage, driver, ancestor.id);
				// A loop stores only its latest checkpoint, so it can resume only
				// at the iteration that failed.
				if (
					typeof segment !== "object" ||
					ancestor.kind.data.iteration !== segment.iteration ||
					metadata.status === "completed"
				) {
					throw new WorkflowReplayError(
						"Cannot replay a failed step from an earlier loop iteration",
					);
				}
				ancestor.kind.data.output = undefined;
				metadata.status = "pending";
				metadata.completedAt = undefined;
				writes.push({
					key: buildEntryMetadataKey(ancestor.id),
					value: serializeEntryMetadata(metadata),
				});
				break;
			}
			case "join":
			case "race": {
				if (
					ancestor.kind.type === "race" &&
					ancestor.kind.data.winner !== null
				) {
					throw new WorkflowReplayError(
						"Cannot replay a failed step inside a race that already has a winner",
					);
				}
				const branchName =
					typeof segment === "number"
						? storage.nameRegistry[segment]
						: undefined;
				if (
					branchName === undefined ||
					ancestor.kind.data.branches[branchName]?.status !== "failed"
				) {
					throw new WorkflowReplayError(
						"Cannot replay a failed step whose branch did not fail",
					);
				}
				ancestor.kind.data.branches[branchName] = { status: "pending" };
				const metadata = storage.entryMetadata.get(ancestor.id);
				if (metadata) {
					metadata.status = "pending";
					metadata.error = undefined;
					metadata.completedAt = undefined;
					writes.push({
						key: buildEntryMetadataKey(ancestor.id),
						value: serializeEntryMetadata(metadata),
					});
				}
				break;
			}
			case "step":
			case "sleep":
			case "message":
			case "rollback_checkpoint":
			case "removed":
			case "version_check":
				throw new WorkflowReplayError(
					`Cannot replay a failed step inside a ${ancestor.kind.type} entry`,
				);
		}
		writes.push({
			key: buildHistoryKey(ancestor.location),
			value: serializeEntry(ancestor),
		});
	}
	writes.push({
		key: buildWorkflowStateKey(),
		value: serializeWorkflowState("sleeping"),
	});

	await driver.commitReplay(writes, [
		buildWorkflowErrorKey(),
		buildWorkflowOutputKey(),
		buildHistoryKey(target.location),
		buildEntryMetadataKey(target.id),
	]);

	for (const [key, entry] of storage.history.entries) {
		if (entry.id === target.id) storage.history.entries.delete(key);
	}
	storage.entryMetadata.delete(target.id);
	storage.state = "sleeping";
	storage.flushedState = "sleeping";
	storage.output = undefined;
	storage.flushedOutput = undefined;
	storage.error = undefined;
	storage.flushedError = undefined;
	return createHistorySnapshot(storage);
}

/**
 * Whether the target's failure is the error that ended its path. The workflow
 * error records how the root path ended and a failed branch records how its
 * path ended. Loops and try blocks rethrow a step's error unchanged. A failure
 * the workflow caught did not end its path, and later work may depend on it.
 */
function failureEndedPath(storage: Storage, target: Entry): boolean {
	let ended = storage.error && formatError(storage.error);
	for (const branch of enclosingBranches(storage, target)) {
		const failure = boundaryFailure(branch.entry);
		if (
			ended === undefined ||
			failure === undefined ||
			normalizeBoundaryError(ended) !== failure
		) {
			return false;
		}
		// A caught join or race on the same path that failed the same way would
		// record the same error, so the error cannot prove which one ended it.
		const path = branchPath(storage, branch.entry);
		for (const other of storage.history.entries.values()) {
			if (
				other.id !== branch.entry.id &&
				boundaryFailure(other) === failure &&
				branchPath(storage, other) === path
			) {
				return false;
			}
		}
		ended = branch.status?.error;
	}
	if (ended === undefined || !stepFailures(storage, target).includes(ended)) {
		return false;
	}
	// Steps on one path can record the same error, but only one ended it.
	const path = branchPath(storage, target);
	for (const entry of storage.history.entries.values()) {
		if (
			entry.id !== target.id &&
			entry.kind.type === "step" &&
			entry.kind.data.output === undefined &&
			storage.entryMetadata.get(entry.id)?.status !== "completed" &&
			branchPath(storage, entry) === path &&
			stepFailures(storage, entry).includes(ended)
		) {
			return false;
		}
	}
	return true;
}

const JOIN_ERROR_PREFIX = "JoinError: Join failed: ";

/**
 * The error a join or race throws once its branches failed, with join branch
 * names sorted because a join lists them in the order they failed.
 */
function boundaryFailure(entry: Entry): string | undefined {
	switch (entry.kind.type) {
		case "join": {
			const failed = Object.entries(entry.kind.data.branches)
				.filter(([, status]) => status.status === "failed")
				.map(([name]) => name)
				.sort();
			return failed.length === 0
				? undefined
				: `${JOIN_ERROR_PREFIX}${failed.join(", ")}`;
		}
		case "race": {
			const branches = Object.values(entry.kind.data.branches);
			const allFailed =
				branches.length > 0 &&
				branches.every((status) => status.status === "failed");
			return allFailed ? "RaceError: All branches failed" : undefined;
		}
		case "step":
		case "loop":
		case "sleep":
		case "message":
		case "rollback_checkpoint":
		case "removed":
		case "version_check":
			return undefined;
	}
}

/** Sorts the branch names of a recorded join error to match `boundaryFailure`. */
function normalizeBoundaryError(error: string): string {
	if (!error.startsWith(JOIN_ERROR_PREFIX)) return error;
	const names = error.slice(JOIN_ERROR_PREFIX.length).split(", ").sort();
	return `${JOIN_ERROR_PREFIX}${names.join(", ")}`;
}

/** The ways a step's recorded error is rethrown when it ends a path. */
function stepFailures(storage: Storage, step: Entry): string[] {
	if (step.kind.type !== "step" || step.kind.data.error === undefined) {
		return [];
	}
	const error = step.kind.data.error;
	const name = storage.nameRegistry[step.location.at(-1) as number];
	const failures = [
		error,
		`StepExhaustedError: Step "${name}" exhausted retries: ${error}`,
	];
	// A timeout without retryOnTimeout fails as a CriticalError.
	const timeout = "StepTimeoutError: ";
	if (error.startsWith(timeout)) {
		failures.push(`CriticalError: ${error.slice(timeout.length)}`);
	}
	return failures;
}

/** Join and race branches that contain the entry, outermost first. */
function enclosingBranches(storage: Storage, entry: Entry) {
	return Array.from(storage.history.entries.values())
		.filter(
			(ancestor) =>
				(ancestor.kind.type === "join" || ancestor.kind.type === "race") &&
				ancestor.location.length < entry.location.length &&
				isLocationPrefix(ancestor.location, entry.location),
		)
		.sort((a, b) => a.location.length - b.location.length)
		.map((ancestor) => {
			const segment = entry.location[ancestor.location.length];
			const name =
				typeof segment === "number" ? storage.nameRegistry[segment] : undefined;
			const branches =
				ancestor.kind.type === "join" || ancestor.kind.type === "race"
					? ancestor.kind.data.branches
					: {};
			return {
				entry: ancestor,
				status: name === undefined ? undefined : branches[name],
			};
		});
}

/** Identifies the sequential path an entry runs on: the root or one branch. */
function branchPath(storage: Storage, entry: Entry): string {
	const innermost = enclosingBranches(storage, entry).at(-1);
	return innermost === undefined
		? ""
		: JSON.stringify(
				entry.location.slice(0, innermost.entry.location.length + 1),
			);
}

// Matches Error.prototype.toString, which recorded step and branch errors use.
function formatError(error: { name: string; message: string }): string {
	if (!error.name) return error.message;
	return error.message ? `${error.name}: ${error.message}` : error.name;
}
