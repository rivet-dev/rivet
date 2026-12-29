import { beforeEach, describe, expect, it, vi } from "vitest";
import { serializeEntryMetadata } from "../schemas/serde.js";
import { buildEntryMetadataKey } from "../src/keys.js";
import {
	CriticalError,
	InMemoryDriver,
	Loop,
	loadStorage,
	replayWorkflowFromStep,
	runWorkflow,
	type WorkflowContextInterface,
} from "../src/testing.js";

function findStepIdByName(
	storage: Awaited<ReturnType<typeof loadStorage>>,
	name: string,
): string | undefined {
	const nameIndex = storage.nameRegistry.indexOf(name);
	if (nameIndex === -1) {
		return undefined;
	}

	return Array.from(storage.history.entries.values()).find(
		(entry) =>
			entry.kind.type === "step" &&
			entry.location[entry.location.length - 1] === nameIndex,
	)?.id;
}

describe("replayWorkflowFromStep", () => {
	let driver: InMemoryDriver;

	beforeEach(() => {
		driver = new InMemoryDriver();
		driver.latency = 2;
	});

	it("rewinds the enclosing join when replaying a completed step inside a join branch", async () => {
		let run = 1;
		const timeline: string[] = [];

		const workflow = async (ctx: WorkflowContextInterface) => {
			const before = await ctx.step("before", async () => {
				timeline.push(`before-${run}`);
				return `before-${run}`;
			});
			const joined = await ctx.join("parallel", {
				a: {
					run: async (branchCtx) =>
						await branchCtx.step("branch-a", async () => {
							timeline.push(`a-${run}`);
							return `a-${run}`;
						}),
				},
				b: {
					run: async (branchCtx) =>
						await branchCtx.step("branch-b", async () => {
							timeline.push(`b-${run}`);
							return `b-${run}`;
						}),
				},
			});
			const after = await ctx.step("after", async () => {
				timeline.push(`after-${run}`);
				return `${before}:${joined.a}:${joined.b}`;
			});
			return after;
		};

		const first = await runWorkflow("wf-join", workflow, undefined, driver)
			.result;
		expect(first).toEqual({
			state: "completed",
			output: "before-1:a-1:b-1",
		});

		const storage = await loadStorage(driver);
		const targetStepId = findStepIdByName(storage, "branch-b");
		expect(targetStepId).toBeDefined();

		run = 2;
		timeline.length = 0;

		await replayWorkflowFromStep("wf-join", driver, targetStepId);
		const second = await runWorkflow("wf-join", workflow, undefined, driver)
			.result;

		expect(second).toEqual({
			state: "completed",
			output: "before-1:a-2:b-2",
		});
		expect(timeline).not.toContain("before-2");
		expect(timeline).toContain("a-2");
		expect(timeline).toContain("b-2");
		expect(timeline[timeline.length - 1]).toBe("after-2");
	});

	it("rewinds the enclosing race when replaying a later step inside the winning branch", async () => {
		let run = 1;
		const timeline: string[] = [];

		const workflow = async (ctx: WorkflowContextInterface) => {
			const before = await ctx.step("before", async () => {
				timeline.push(`before-${run}`);
				return `before-${run}`;
			});
			const winner = await ctx.race("first-wins", [
				{
					name: "fast",
					run: async (branchCtx) => {
						const firstPart = await branchCtx.step(
							"fast-step-1",
							async () => {
								timeline.push(`fast1-${run}`);
								return `fast1-${run}`;
							},
						);
						return await branchCtx.step("fast-step-2", async () => {
							timeline.push(`fast2-${run}`);
							return `${firstPart}+fast2-${run}`;
						});
					},
				},
				{
					name: "slow",
					run: async (branchCtx) => {
						await branchCtx.sleep("slow-wait", 60_000);
						return "slow";
					},
				},
			]);
			const after = await ctx.step("after", async () => {
				timeline.push(`after-${run}`);
				return `${before}:${winner.winner}:${winner.value}`;
			});
			return after;
		};

		const first = await runWorkflow("wf-race", workflow, undefined, driver)
			.result;
		expect(first).toEqual({
			state: "completed",
			output: "before-1:fast:fast1-1+fast2-1",
		});

		const storage = await loadStorage(driver);
		const targetStepId = findStepIdByName(storage, "fast-step-2");
		expect(targetStepId).toBeDefined();

		run = 2;
		timeline.length = 0;

		await replayWorkflowFromStep("wf-race", driver, targetStepId);
		const second = await runWorkflow("wf-race", workflow, undefined, driver)
			.result;

		expect(second).toEqual({
			state: "completed",
			output: "before-1:fast:fast1-2+fast2-2",
		});
		expect(timeline).toEqual(["fast1-2", "fast2-2", "after-2"]);
	});

	it("rewinds the outermost loop when replaying a completed step inside nested loops", async () => {
		let run = 1;
		const timeline: string[] = [];

		const workflow = async (ctx: WorkflowContextInterface) => {
			const before = await ctx.step("before", async () => {
				timeline.push(`before-${run}`);
				return `before-${run}`;
			});
			const nested = await ctx.loop({
				name: "outer",
				state: 0,
				run: async (outerCtx, outerIndex) => {
					const innerOutput = await outerCtx.loop({
						name: "inner",
						state: 0,
						run: async (innerCtx, innerIndex) => {
							const value = await innerCtx.step(
								"work",
								async () => {
									timeline.push(
										`work-${outerIndex}-${innerIndex}-${run}`,
									);
									return `work-${outerIndex}-${innerIndex}-${run}`;
								},
							);
							return Loop.break(value);
						},
					});
					return Loop.break(innerOutput);
				},
			});
			const after = await ctx.step("after", async () => {
				timeline.push(`after-${run}`);
				return `${before}:${nested}`;
			});
			return after;
		};

		const first = await runWorkflow(
			"wf-nested-loop",
			workflow,
			undefined,
			driver,
		).result;
		expect(first).toEqual({
			state: "completed",
			output: "before-1:work-0-0-1",
		});

		const storage = await loadStorage(driver);
		const targetStepId = findStepIdByName(storage, "work");
		expect(targetStepId).toBeDefined();

		run = 2;
		timeline.length = 0;

		await replayWorkflowFromStep("wf-nested-loop", driver, targetStepId);
		const second = await runWorkflow(
			"wf-nested-loop",
			workflow,
			undefined,
			driver,
		).result;

		expect(second).toEqual({
			state: "completed",
			output: "before-1:work-0-0-2",
		});
		expect(timeline).toEqual(["work-0-0-2", "after-2"]);
	});

	it("rewinds the outermost join when replaying a step inside a loop nested in a join", async () => {
		let run = 1;
		const timeline: string[] = [];

		const workflow = async (ctx: WorkflowContextInterface) => {
			const before = await ctx.step("before", async () => {
				timeline.push(`before-${run}`);
				return `before-${run}`;
			});
			const joined = await ctx.join("outer-join", {
				left: {
					run: async (branchCtx) =>
						await branchCtx.step("left-step", async () => {
							timeline.push(`left-${run}`);
							return `left-${run}`;
						}),
				},
				right: {
					run: async (branchCtx) =>
						await branchCtx.loop({
							name: "inner-loop",
							state: 0,
							run: async (loopCtx) => {
								const out = await loopCtx.step(
									"loop-work",
									async () => {
										timeline.push(`loop-${run}`);
										return `loop-${run}`;
									},
								);
								return Loop.break(out);
							},
						}),
				},
			});
			return `${before}:${joined.left}:${joined.right}`;
		};

		const first = await runWorkflow("wf-mixed", workflow, undefined, driver)
			.result;
		expect(first).toEqual({
			state: "completed",
			output: "before-1:left-1:loop-1",
		});

		const storage = await loadStorage(driver);
		const targetStepId = findStepIdByName(storage, "loop-work");
		expect(targetStepId).toBeDefined();

		run = 2;
		timeline.length = 0;

		await replayWorkflowFromStep("wf-mixed", driver, targetStepId);
		const second = await runWorkflow(
			"wf-mixed",
			workflow,
			undefined,
			driver,
		).result;

		expect(second).toEqual({
			state: "completed",
			output: "before-1:left-2:loop-2",
		});
		expect(timeline).not.toContain("before-2");
		expect(timeline).toContain("left-2");
		expect(timeline).toContain("loop-2");
	});

	it("preserves earlier sleep, queue.next with timeout, rollbackCheckpoint, getVersion, removed, join, and race entries while removing later ones", async () => {
		let run = 1;
		const timeline: string[] = [];

		await driver.messageDriver.addMessage({
			id: "msg-before",
			name: "order",
			data: { orderId: "ord-42" },
			sentAt: Date.now(),
		});
		await driver.messageDriver.addMessage({
			id: "msg-after-1",
			name: "confirm",
			data: { ok: "first" },
			sentAt: Date.now(),
		});

		const workflow = async (ctx: WorkflowContextInterface) => {
			await ctx.rollbackCheckpoint("cp");
			const version = await ctx.getVersion("v", 2);
			await ctx.removed("old-step", "step");
			await ctx.sleep("initial-sleep", 5);
			const msg = await ctx.queue.next<{ orderId: string }>("inbox", {
				names: ["order"],
				timeout: 5_000,
			});
			const joined = await ctx.join("pre-join", {
				only: {
					run: async (branchCtx) =>
						await branchCtx.step("pre-join-step", async () => {
							timeline.push(`pre-join-${run}`);
							return `j-${run}`;
						}),
				},
			});
			const raced = await ctx.race("pre-race", [
				{
					name: "win",
					run: async (branchCtx) =>
						await branchCtx.step("pre-race-step", async () => {
							timeline.push(`pre-race-${run}`);
							return `r-${run}`;
						}),
				},
			]);
			const targetStep = await ctx.step({
				name: "commit",
				run: async () => {
					timeline.push(`commit-${run}`);
					return `${msg.body.orderId}-v${version}-${joined.only}-${raced.value}-commit-${run}`;
				},
				rollback: async () => {},
			});
			await ctx.sleep("post-sleep", 5);
			await ctx.removed("post-removed", "step");
			const confirm = await ctx.queue.next<{ ok: string }>(
				"post-confirm",
				{
					names: ["confirm"],
					timeout: 5_000,
				},
			);
			return `${targetStep}:${confirm.body.ok}`;
		};

		const first = await runWorkflow(
			"wf-preserve-earlier",
			workflow,
			undefined,
			driver,
		).result;
		expect(first).toEqual({
			state: "completed",
			output: "ord-42-v2-j-1-r-1-commit-1:first",
		});

		const storage = await loadStorage(driver);
		const commitStepId = findStepIdByName(storage, "commit");
		expect(commitStepId).toBeDefined();

		run = 2;
		timeline.length = 0;

		const snapshot = await replayWorkflowFromStep(
			"wf-preserve-earlier",
			driver,
			commitStepId,
		);
		expect(
			snapshot.entries.some((e) => e.kind.type === "rollback_checkpoint"),
		).toBe(true);
		expect(
			snapshot.entries.some((e) => e.kind.type === "version_check"),
		).toBe(true);
		expect(
			snapshot.entries.filter((e) => e.kind.type === "removed"),
		).toHaveLength(1);
		expect(snapshot.entries.some((e) => e.kind.type === "join")).toBe(true);
		expect(snapshot.entries.some((e) => e.kind.type === "race")).toBe(true);
		// Pre-commit sleeps: initial-sleep + inbox:deadline (post-sleep and post-confirm:deadline removed).
		expect(
			snapshot.entries.filter((e) => e.kind.type === "sleep"),
		).toHaveLength(2);
		// Pre-commit queue entries: inbox:count + inbox:0 (post-confirm entries removed).
		expect(
			snapshot.entries.filter((e) => e.kind.type === "message"),
		).toHaveLength(2);

		await driver.messageDriver.addMessage({
			id: "msg-after-2",
			name: "confirm",
			data: { ok: "second" },
			sentAt: Date.now(),
		});

		const second = await runWorkflow(
			"wf-preserve-earlier",
			workflow,
			undefined,
			driver,
		).result;

		expect(second).toEqual({
			state: "completed",
			output: "ord-42-v2-j-1-r-1-commit-2:second",
		});
		expect(timeline).toEqual(["commit-2"]);
	});

	it("rewinds a legacy join entry that has no persisted metadata", async () => {
		let run = 1;
		const timeline: string[] = [];

		const workflow = async (ctx: WorkflowContextInterface) => {
			const before = await ctx.step("before", async () => {
				timeline.push(`before-${run}`);
				return `before-${run}`;
			});
			const joined = await ctx.join("legacy-join", {
				a: {
					run: async (branchCtx) =>
						await branchCtx.step("branch-a", async () => {
							timeline.push(`a-${run}`);
							return `a-${run}`;
						}),
				},
				b: {
					run: async (branchCtx) =>
						await branchCtx.step("branch-b", async () => {
							timeline.push(`b-${run}`);
							return `b-${run}`;
						}),
				},
			});
			const after = await ctx.step("after", async () => {
				timeline.push(`after-${run}`);
				return `${before}:${joined.a}:${joined.b}`;
			});
			return after;
		};

		await runWorkflow("wf-legacy-join", workflow, undefined, driver).result;

		const storage = await loadStorage(driver);
		const joinEntry = Array.from(storage.history.entries.values()).find(
			(entry) => entry.kind.type === "join",
		);
		expect(joinEntry).toBeDefined();
		if (!joinEntry) {
			throw new Error("Expected join entry in workflow history");
		}
		// Simulate persisted history from an older engine version without join metadata.
		await driver.delete(buildEntryMetadataKey(joinEntry.id));

		const targetStepId = findStepIdByName(storage, "branch-b");
		expect(targetStepId).toBeDefined();

		run = 2;
		timeline.length = 0;

		await replayWorkflowFromStep("wf-legacy-join", driver, targetStepId);
		const second = await runWorkflow(
			"wf-legacy-join",
			workflow,
			undefined,
			driver,
		).result;

		expect(second).toEqual({
			state: "completed",
			output: "before-1:a-2:b-2",
		});
		expect(timeline).not.toContain("before-2");
		expect(timeline).toContain("a-2");
		expect(timeline).toContain("b-2");
		expect(timeline[timeline.length - 1]).toBe("after-2");
	});

	it("deletes post-target legacy metadata-less entries and child sleeps under later joins without leaving orphans", async () => {
		let run = 1;
		await driver.messageDriver.addMessage({
			id: "legacy-pre-msg",
			name: "pre",
			data: "p1",
			sentAt: Date.now(),
		});
		await driver.messageDriver.addMessage({
			id: "legacy-post-msg-1",
			name: "post",
			data: "q1",
			sentAt: Date.now(),
		});

		const workflow = async (ctx: WorkflowContextInterface) => {
			await ctx.rollbackCheckpoint("pre-cp");
			await ctx.sleep("pre-sleep", 2);
			const preMsg = await ctx.queue.next<string>("pre-q", {
				names: ["pre"],
			});
			const targetOut = await ctx.step("target", async () => {
				return `${preMsg.body}:t${run}`;
			});
			await ctx.sleep("post-sleep", 2);
			const postMsg = await ctx.queue.next<string>("post-q", {
				names: ["post"],
				timeout: 5_000,
			});
			await ctx.rollbackCheckpoint("post-cp");
			const postVersion = await ctx.getVersion("post-ver", 2);
			await ctx.removed("post-removed", "step");
			const mixedJoin = await ctx.join("post-join-mixed", {
				a: {
					run: async (branchCtx) => {
						await branchCtx.sleep("join-sleep", 2);
						return await branchCtx.step(
							"join-step",
							async () => `jm-${run}`,
						);
					},
				},
			});
			const sleepOnlyJoin = await ctx.join("post-join-sleep-only", {
				only: {
					run: async (branchCtx) => {
						await branchCtx.sleep("only-sleep", 2);
						return `js-${run}`;
					},
				},
			});
			return `${targetOut}:${postMsg.body}:v${postVersion}:${mixedJoin.a}:${sleepOnlyJoin.only}`;
		};

		const first = await runWorkflow(
			"wf-legacy-post",
			workflow,
			undefined,
			driver,
		).result;
		expect(first).toEqual({
			state: "completed",
			output: "p1:t1:q1:v2:jm-1:js-1",
		});

		const storage = await loadStorage(driver);
		// Strip metadata from every non-step/non-loop entry to simulate history
		// persisted by an older engine version.
		for (const entry of storage.history.entries.values()) {
			if (entry.kind.type !== "step" && entry.kind.type !== "loop") {
				await driver.delete(buildEntryMetadataKey(entry.id));
			}
		}

		const targetStepId = findStepIdByName(storage, "target");
		expect(targetStepId).toBeDefined();

		const snapshot = await replayWorkflowFromStep(
			"wf-legacy-post",
			driver,
			targetStepId,
		);
		// Only pre-target entries remain (pre-cp, pre-sleep, pre-q:count, pre-q:0).
		expect(snapshot.entries.map((e) => e.kind.type).sort()).toEqual([
			"message",
			"message",
			"rollback_checkpoint",
			"sleep",
		]);
		const reloaded = await loadStorage(driver);
		expect(reloaded.history.entries.size).toBe(4);

		run = 2;
		await driver.messageDriver.addMessage({
			id: "legacy-post-msg-2",
			name: "post",
			data: "q2",
			sentAt: Date.now(),
		});

		const second = await runWorkflow(
			"wf-legacy-post",
			workflow,
			undefined,
			driver,
		).result;
		expect(second).toEqual({
			state: "completed",
			output: "p1:t2:q2:v2:jm-2:js-2",
		});
	});

	it("preserves earlier entries with lexicographically larger names when created within the same millisecond", async () => {
		driver.latency = 0;
		const fixedNow = 1_700_000_000_000;
		const nowSpy = vi.spyOn(Date, "now").mockReturnValue(fixedNow);
		try {
			let run = 1;
			const timeline: string[] = [];

			const workflow = async (ctx: WorkflowContextInterface) => {
				await ctx.rollbackCheckpoint("zzz-cp");
				const version = await ctx.getVersion("yyy-ver", 2);
				await ctx.sleep("xxx-sleep", 0);
				const target = await ctx.step("mmm-target", async () => {
					timeline.push(`target-${run}`);
					return `v${version}-t${run}`;
				});
				const after = await ctx.step("aaa-after", async () => {
					timeline.push(`after-${run}`);
					return `${target}-a${run}`;
				});
				return after;
			};

			const first = await runWorkflow(
				"wf-same-ms",
				workflow,
				undefined,
				driver,
			).result;
			expect(first).toEqual({
				state: "completed",
				output: "v2-t1-a1",
			});

			const storage = await loadStorage(driver);
			const targetStepId = findStepIdByName(storage, "mmm-target");
			expect(targetStepId).toBeDefined();

			run = 2;
			timeline.length = 0;

			const snapshot = await replayWorkflowFromStep(
				"wf-same-ms",
				driver,
				targetStepId,
			);
			expect(snapshot.entries.map((e) => e.kind.type).sort()).toEqual([
				"rollback_checkpoint",
				"sleep",
				"version_check",
			]);

			const second = await runWorkflow(
				"wf-same-ms",
				workflow,
				undefined,
				driver,
			).result;
			expect(second).toEqual({
				state: "completed",
				output: "v2-t2-a2",
			});
			expect(timeline).toEqual(["target-2", "after-2"]);
		} finally {
			nowSpy.mockRestore();
		}
	});

	it("records pending metadata while sleeping and completed/failed metadata when entries settle", async () => {
		await driver.messageDriver.addMessage({
			id: "status-msg",
			name: "ev",
			data: "ok",
			sentAt: Date.now(),
		});

		// 1. Sleeping workflow keeps sleep metadata as "pending" (not "running").
		const sleepingWorkflow = async (ctx: WorkflowContextInterface) => {
			await ctx.sleep("long-sleep", 60_000);
			return "done";
		};
		const sleepingResult = await runWorkflow(
			"wf-status-sleep",
			sleepingWorkflow,
			undefined,
			driver,
		).result;
		expect(sleepingResult.state).toBe("sleeping");

		const sleepingStorage = await loadStorage(driver);
		const sleepEntry = Array.from(
			sleepingStorage.history.entries.values(),
		).find((entry) => entry.kind.type === "sleep");
		expect(sleepEntry).toBeDefined();
		const sleepMeta = sleepEntry
			? sleepingStorage.entryMetadata.get(sleepEntry.id)
			: undefined;
		expect(sleepMeta?.status).toBe("pending");
		expect(sleepMeta?.completedAt).toBeUndefined();

		// 2. Completed workflow marks all settled entry kinds as "completed" with completedAt.
		const fullDriver = new InMemoryDriver();
		fullDriver.latency = 0;
		await fullDriver.messageDriver.addMessage({
			id: "status-msg-2",
			name: "ev",
			data: "ok",
			sentAt: Date.now(),
		});

		const completedWorkflow = async (ctx: WorkflowContextInterface) => {
			await ctx.rollbackCheckpoint("cp");
			await ctx.getVersion("ver", 2);
			await ctx.removed("old", "step");
			await ctx.sleep("done-sleep", 0);
			await ctx.queue.next("q", { names: ["ev"], timeout: 5_000 });
			await ctx.join("ok-join", {
				a: { run: async (c) => await c.step("ja", async () => 1) },
			});
			await ctx.race("ok-race", [
				{
					name: "w",
					run: async (c) => await c.step("rw", async () => 2),
				},
			]);
			await ctx.try("failing-join-block", async (tryCtx) => {
				await tryCtx.join("fail-join", {
					bad: {
						run: async (c) =>
							await c.step("bad-step", async () => {
								throw new CriticalError("join-boom");
							}),
					},
				});
			});
			await ctx.try("failing-race-block", async (tryCtx) => {
				await tryCtx.race("fail-race", [
					{
						name: "bad",
						run: async (c) =>
							await c.step("bad-race-step", async () => {
								throw new CriticalError("race-boom");
							}),
					},
				]);
			});
			return "ok";
		};

		const fullResult = await runWorkflow(
			"wf-status-full",
			completedWorkflow,
			undefined,
			fullDriver,
		).result;
		expect(fullResult).toEqual({ state: "completed", output: "ok" });

		const fullStorage = await loadStorage(fullDriver);
		for (const [key, entry] of fullStorage.history.entries) {
			const meta = fullStorage.entryMetadata.get(entry.id);
			expect(meta, `missing metadata for ${key}`).toBeDefined();
			if (
				key.endsWith("fail-join") ||
				key.endsWith("fail-race") ||
				key.endsWith("bad-step") ||
				key.endsWith("bad-race-step")
			) {
				expect(
					meta?.status === "failed" || meta?.status === "exhausted",
					`unexpected status ${meta?.status} for ${key}`,
				).toBe(true);
			} else {
				expect(meta?.status, `expected completed for ${key}`).toBe(
					"completed",
				);
				expect(
					meta?.completedAt,
					`expected completedAt for ${key}`,
				).toBeDefined();
			}
		}
	});

	it("supports full replay, enforces the running-step guard, and rewinds multi-iteration loops", async () => {
		let run = 1;
		const timeline: string[] = [];

		const workflow = async (ctx: WorkflowContextInterface) => {
			await ctx.step("before", async () => {
				timeline.push(`before-${run}`);
				return `b-${run}`;
			});
			const loopOut = await ctx.loop({
				name: "counter",
				state: 0,
				run: async (loopCtx, i) => {
					await loopCtx.step(`iter-${i}`, async () => {
						timeline.push(`iter-${i}-${run}`);
						return i;
					});
					if (i >= 2) {
						return Loop.break(`done-${run}`);
					}
					return Loop.continue(i + 1);
				},
			});
			return loopOut;
		};

		await runWorkflow("wf-controls", workflow, undefined, driver).result;

		// Multi-iteration loop replay from iteration 2 rewinds the entire loop from iteration 0.
		const storage = await loadStorage(driver);
		const iter2Id = findStepIdByName(storage, "iter-2");
		expect(iter2Id).toBeDefined();

		run = 2;
		timeline.length = 0;

		await replayWorkflowFromStep("wf-controls", driver, iter2Id);
		const afterLoopReplay = await runWorkflow(
			"wf-controls",
			workflow,
			undefined,
			driver,
		).result;
		expect(afterLoopReplay).toEqual({
			state: "completed",
			output: "done-2",
		});
		expect(timeline).toEqual(["iter-0-2", "iter-1-2", "iter-2-2"]);

		// Full replay (entryId omitted) clears all entries and re-runs from the beginning.
		run = 3;
		timeline.length = 0;

		const fullSnapshot = await replayWorkflowFromStep(
			"wf-controls",
			driver,
		);
		expect(fullSnapshot.entries).toHaveLength(0);
		await runWorkflow("wf-controls", workflow, undefined, driver).result;
		expect(timeline).toEqual([
			"before-3",
			"iter-0-3",
			"iter-1-3",
			"iter-2-3",
		]);

		// Running-step guard rejects replay when an earlier entry is still running.
		const reloaded = await loadStorage(driver);
		const beforeId = findStepIdByName(reloaded, "before");
		const iter2IdAfter = findStepIdByName(reloaded, "iter-2");
		expect(beforeId).toBeDefined();
		expect(iter2IdAfter).toBeDefined();
		if (!beforeId || !iter2IdAfter) {
			throw new Error("Expected step ids");
		}
		const beforeMeta = reloaded.entryMetadata.get(beforeId);
		expect(beforeMeta).toBeDefined();
		if (!beforeMeta) {
			throw new Error("Expected before metadata");
		}
		beforeMeta.status = "running";
		await driver.set(
			buildEntryMetadataKey(beforeId),
			serializeEntryMetadata(beforeMeta),
		);

		await expect(
			replayWorkflowFromStep("wf-controls", driver, iter2IdAfter),
		).rejects.toThrow(
			"Cannot replay a workflow while a step is currently running",
		);
	});

	it("does not fabricate new metadata for settled legacy join, race, or sleep entries on resume before replay", async () => {
		let run = 1;
		const timeline: string[] = [];

		const workflow = async (ctx: WorkflowContextInterface) => {
			await ctx.sleep("legacy-sleep", 0);
			const joined = await ctx.join("legacy-settled-join", {
				a: {
					run: async (branchCtx) =>
						await branchCtx.step("join-a", async () => {
							timeline.push(`join-a-${run}`);
							return `a-${run}`;
						}),
				},
			});
			await ctx.try("legacy-failed-race-block", async (tryCtx) => {
				await tryCtx.race("legacy-failed-race", [
					{
						name: "only",
						run: async (branchCtx) =>
							await branchCtx.step("race-fail", async () => {
								throw new CriticalError("race-fail");
							}),
					},
				]);
			});
			const mid = await ctx.step("mid", async () => {
				timeline.push(`mid-${run}`);
				return `${joined.a}:mid-${run}`;
			});
			await ctx.sleep("pause", 60_000);
			return `${mid}:end`;
		};

		const first = await runWorkflow(
			"wf-legacy-resume",
			workflow,
			undefined,
			driver,
		).result;
		expect(first.state).toBe("sleeping");

		const beforeResume = await loadStorage(driver);
		const legacySleep = Array.from(
			beforeResume.history.entries.values(),
		).find(
			(entry) =>
				entry.kind.type === "sleep" &&
				entry.kind.data.state === "completed",
		);
		const legacyJoin = Array.from(
			beforeResume.history.entries.values(),
		).find((entry) => entry.kind.type === "join");
		const legacyRace = Array.from(
			beforeResume.history.entries.values(),
		).find((entry) => entry.kind.type === "race");
		expect(legacySleep).toBeDefined();
		expect(legacyJoin).toBeDefined();
		expect(legacyRace).toBeDefined();
		if (!legacySleep || !legacyJoin || !legacyRace) {
			throw new Error("Expected legacy entries before resume");
		}

		// Simulate history written by an older engine without metadata on
		// sleep, join, and race entries.
		await driver.delete(buildEntryMetadataKey(legacySleep.id));
		await driver.delete(buildEntryMetadataKey(legacyJoin.id));
		await driver.delete(buildEntryMetadataKey(legacyRace.id));

		// Resume so executeSleep, executeJoin, and executeRace all run their
		// settled-replay paths on the new engine.
		const resumed = await runWorkflow(
			"wf-legacy-resume",
			workflow,
			undefined,
			driver,
		).result;
		expect(resumed.state).toBe("sleeping");

		const afterResume = await loadStorage(driver);
		expect(afterResume.entryMetadata.get(legacySleep.id)).toBeUndefined();
		expect(afterResume.entryMetadata.get(legacyJoin.id)).toBeUndefined();
		expect(afterResume.entryMetadata.get(legacyRace.id)).toBeUndefined();

		const midId = findStepIdByName(afterResume, "mid");
		expect(midId).toBeDefined();

		run = 2;
		timeline.length = 0;

		const snapshot = await replayWorkflowFromStep(
			"wf-legacy-resume",
			driver,
			midId,
		);
		expect(snapshot.entries.some((e) => e.id === legacySleep.id)).toBe(
			true,
		);
		expect(snapshot.entries.some((e) => e.id === legacyJoin.id)).toBe(true);
		expect(snapshot.entries.some((e) => e.id === legacyRace.id)).toBe(true);

		const replayed = await runWorkflow(
			"wf-legacy-resume",
			workflow,
			undefined,
			driver,
		).result;
		expect(replayed.state).toBe("sleeping");
		expect(timeline).toEqual(["mid-2"]);
	});

	it("resets join and race ancestor metadata to pending when replaying a failed branch step", async () => {
		let shouldFailJoin = true;
		const joinWorkflow = async (ctx: WorkflowContextInterface) => {
			const res = await ctx.join("j", {
				a: {
					run: async (branchCtx) =>
						await branchCtx.step("ok", async () => "ok"),
				},
				b: {
					run: async (branchCtx) =>
						await branchCtx.step("flaky", async () => {
							if (shouldFailJoin) {
								throw new CriticalError("join-branch-failed");
							}
							return "recovered";
						}),
				},
			});
			return `${res.a}:${res.b}`;
		};

		await expect(
			runWorkflow(
				"wf-failed-join-replay",
				joinWorkflow,
				undefined,
				driver,
			).result,
		).rejects.toThrow();

		const failedJoinStorage = await loadStorage(driver);
		const joinEntry = Array.from(
			failedJoinStorage.history.entries.values(),
		).find((entry) => entry.kind.type === "join");
		const flakyId = findStepIdByName(failedJoinStorage, "flaky");
		expect(joinEntry).toBeDefined();
		expect(flakyId).toBeDefined();
		if (!joinEntry || !flakyId) {
			throw new Error("Expected join and flaky step");
		}
		expect(failedJoinStorage.entryMetadata.get(joinEntry.id)?.status).toBe(
			"failed",
		);
		expect(
			failedJoinStorage.entryMetadata.get(joinEntry.id)?.error,
		).toBeDefined();

		await replayWorkflowFromStep("wf-failed-join-replay", driver, flakyId);

		const reopenedJoinStorage = await loadStorage(driver);
		const reopenedJoinMeta = reopenedJoinStorage.entryMetadata.get(
			joinEntry.id,
		);
		expect(reopenedJoinMeta?.status).toBe("pending");
		expect(reopenedJoinMeta?.error).toBeUndefined();

		shouldFailJoin = false;
		const recoveredJoin = await runWorkflow(
			"wf-failed-join-replay",
			joinWorkflow,
			undefined,
			driver,
		).result;
		expect(recoveredJoin).toEqual({
			state: "completed",
			output: "ok:recovered",
		});

		const completedJoinStorage = await loadStorage(driver);
		expect(
			completedJoinStorage.entryMetadata.get(joinEntry.id)?.status,
		).toBe("completed");
		expect(
			completedJoinStorage.entryMetadata.get(joinEntry.id)?.completedAt,
		).toBeDefined();

		// Same verification for race when all branches fail.
		const raceDriver = new InMemoryDriver();
		raceDriver.latency = 0;
		let shouldFailRace = true;
		const raceWorkflow = async (ctx: WorkflowContextInterface) => {
			const res = await ctx.race("r", [
				{
					name: "only",
					run: async (branchCtx) =>
						await branchCtx.step("race-flaky", async () => {
							if (shouldFailRace) {
								throw new CriticalError("race-branch-failed");
							}
							return "won";
						}),
				},
			]);
			return `${res.winner}:${res.value}`;
		};

		await expect(
			runWorkflow(
				"wf-failed-race-replay",
				raceWorkflow,
				undefined,
				raceDriver,
			).result,
		).rejects.toThrow();

		const failedRaceStorage = await loadStorage(raceDriver);
		const raceEntry = Array.from(
			failedRaceStorage.history.entries.values(),
		).find((entry) => entry.kind.type === "race");
		const raceFlakyId = findStepIdByName(failedRaceStorage, "race-flaky");
		expect(raceEntry).toBeDefined();
		expect(raceFlakyId).toBeDefined();
		if (!raceEntry || !raceFlakyId) {
			throw new Error("Expected race and flaky step");
		}
		expect(failedRaceStorage.entryMetadata.get(raceEntry.id)?.status).toBe(
			"failed",
		);

		await replayWorkflowFromStep(
			"wf-failed-race-replay",
			raceDriver,
			raceFlakyId,
		);

		const reopenedRaceStorage = await loadStorage(raceDriver);
		const reopenedRaceMeta = reopenedRaceStorage.entryMetadata.get(
			raceEntry.id,
		);
		expect(reopenedRaceMeta?.status).toBe("pending");
		expect(reopenedRaceMeta?.error).toBeUndefined();

		shouldFailRace = false;
		const recoveredRace = await runWorkflow(
			"wf-failed-race-replay",
			raceWorkflow,
			undefined,
			raceDriver,
		).result;
		expect(recoveredRace).toEqual({
			state: "completed",
			output: "only:won",
		});

		const completedRaceStorage = await loadStorage(raceDriver);
		expect(
			completedRaceStorage.entryMetadata.get(raceEntry.id)?.status,
		).toBe("completed");
	});
});
