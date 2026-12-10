// @ts-nocheck

import { describe, expect, test, vi } from "vitest";
import { HIBERNATION_SLEEP_TIMEOUT } from "../../fixtures/driver-test-suite/hibernation";
import { describeDriverMatrix } from "./shared-matrix";
import { setupDriverTest, waitFor } from "./shared-utils";

const CONNECTION_READY_TIMEOUT_MS = 15_000;

describeDriverMatrix("Actor Conn Hibernation", (driverTestConfig) => {
	describe.skipIf(driverTestConfig.skip?.hibernation)(
		"Connection Hibernation",
		() => {
			test("basic conn hibernation", async (c) => {
				const { client } = await setupDriverTest(c, driverTestConfig);

				// Create actor with connection
				const hibernatingActor = client.hibernationActor
					.getOrCreate()
					.connect();

				// Initial RPC call
				const ping1 = await hibernatingActor.ping();
				expect(ping1).toBe("pong");

				// Trigger sleep
				await hibernatingActor.triggerSleep();

				// Wait for actor to sleep (give it time to hibernate)
				await waitFor(
					driverTestConfig,
					HIBERNATION_SLEEP_TIMEOUT + 100,
				);

				// Call RPC again - this should wake the actor and work
				const ping2 = await hibernatingActor.ping();
				expect(ping2).toBe("pong");

				// Clean up
				await hibernatingActor.dispose();
			});

			test("conn state persists through hibernation", async (c) => {
				const { client } = await setupDriverTest(c, driverTestConfig);

				// Create actor with connection
				const hibernatingActor = client.hibernationActor
					.getOrCreate()
					.connect();

				// Increment connection count
				const count1 = await hibernatingActor.connIncrement();
				expect(count1).toBe(1);

				const count2 = await hibernatingActor.connIncrement();
				expect(count2).toBe(2);

				// Get initial lifecycle counts
				const initialLifecycle =
					await hibernatingActor.getConnLifecycleCounts();
				expect(initialLifecycle.connectCount).toBe(1);
				expect(initialLifecycle.disconnectCount).toBe(0);

				// Get initial actor counts
				const initialActorCounts =
					await hibernatingActor.getActorCounts();
				expect(initialActorCounts.wakeCount).toBe(1);
				expect(initialActorCounts.sleepCount).toBe(0);

				// Trigger sleep
				await hibernatingActor.triggerSleep();

				// Wait for actor to sleep
				await waitFor(
					driverTestConfig,
					HIBERNATION_SLEEP_TIMEOUT + 100,
				);

				// Check that connection state persisted
				const count3 = await hibernatingActor.getConnCount();
				expect(count3).toBe(2);

				// Verify lifecycle hooks:
				// - onDisconnect and onConnect should NOT be called during sleep/wake
				// - onSleep and onWake should be called
				const finalLifecycle =
					await hibernatingActor.getConnLifecycleCounts();
				expect(finalLifecycle.connectCount).toBe(1); // No additional connects
				expect(finalLifecycle.disconnectCount).toBe(0); // No disconnects

				const finalActorCounts =
					await hibernatingActor.getActorCounts();
				expect(finalActorCounts.wakeCount).toBe(2); // Woke up once more
				expect(finalActorCounts.sleepCount).toBe(1); // Slept once

				// Clean up
				await hibernatingActor.dispose();
			});

			test("onOpen is not emitted again after hibernation wake", async (c) => {
				const { client } = await setupDriverTest(c, driverTestConfig);

				const hibernatingActor = client.hibernationActor
					.getOrCreate(["onopen-once"])
					.connect();

				let openCount = 0;
				hibernatingActor.onOpen(() => {
					openCount += 1;
				});

				// Poll until the connection handshake finishes and the async onOpen callback has fired.
				await vi.waitFor(
					() => {
						expect(hibernatingActor.isConnected).toBe(true);
						expect(openCount).toBe(1);
					},
					{
						timeout: CONNECTION_READY_TIMEOUT_MS,
						interval: 100,
					},
				);

				for (let i = 0; i < 2; i++) {
					await hibernatingActor.triggerSleep();
					await waitFor(
						driverTestConfig,
						HIBERNATION_SLEEP_TIMEOUT + 100,
					);

					const ping = await hibernatingActor.ping();
					expect(ping).toBe("pong");

					const actorCounts = await hibernatingActor.getActorCounts();
					expect(actorCounts.sleepCount).toBe(i + 1);
					expect(actorCounts.wakeCount).toBe(i + 2);
					expect(openCount).toBe(1);
				}

				await hibernatingActor.dispose();
			});

			test("without canHibernateWebSocket, a connection closes when its actor sleeps and the client reconnects", async (c) => {
				const { client } = await setupDriverTest(c, driverTestConfig);
				const connection = client.sleep
					.getOrCreate(["no-hibernation"])
					.connect();

				let openCount = 0;
				connection.onOpen(() => {
					openCount += 1;
				});

				// Poll until the connection handshake finishes and the async onOpen callback has fired.
				await vi.waitFor(
					() => {
						expect(connection.isConnected).toBe(true);
						expect(openCount).toBe(1);
					},
					{
						timeout: CONNECTION_READY_TIMEOUT_MS,
						interval: 100,
					},
				);

				await connection.triggerSleep();
				// The client reconnects on its own after the sleep closes its WebSocket.
				await vi.waitFor(
					() => {
						expect(openCount).toBe(2);
					},
					{
						timeout: CONNECTION_READY_TIMEOUT_MS,
						interval: 100,
					},
				);
				expect(await connection.getCounts()).toEqual({
					startCount: 2,
					sleepCount: 1,
				});

				await connection.dispose();
			});

			test("a message acked before an earlier action finishes survives hibernation", async (c) => {
				const { client } = await setupDriverTest(c, driverTestConfig);

				const hibernatingActor = client.hibernationActor
					.getOrCreate(["out-of-order-ack"])
					.connect();

				let openCount = 0;
				hibernatingActor.onOpen(() => {
					openCount += 1;
				});

				// Poll until the connection handshake finishes and the async onOpen callback has fired.
				await vi.waitFor(
					() => {
						expect(hibernatingActor.isConnected).toBe(true);
						expect(openCount).toBe(1);
					},
					{
						timeout: CONNECTION_READY_TIMEOUT_MS,
						interval: 100,
					},
				);

				// The subscription and the sleep request are acked as soon as they are
				// handled, while the action sent before them is acked only when it
				// finishes. The action's ack is therefore the last one before sleep.
				const slowPing = hibernatingActor.slowPing(300);
				await waitFor(driverTestConfig, 50);
				hibernatingActor.on("hibernationTick", () => {});
				await hibernatingActor.triggerSleep();
				expect(await slowPing).toBe("pong");

				await waitFor(
					driverTestConfig,
					HIBERNATION_SLEEP_TIMEOUT + 100,
				);

				// The message that wakes the actor must be delivered on the same socket.
				expect(await hibernatingActor.ping()).toBe("pong");

				const actorCounts = await hibernatingActor.getActorCounts();
				expect(actorCounts.sleepCount).toBe(1);
				expect(actorCounts.wakeCount).toBe(2);

				const lifecycle =
					await hibernatingActor.getConnLifecycleCounts();
				expect(lifecycle.connectCount).toBe(1);
				expect(lifecycle.disconnectCount).toBe(0);
				expect(openCount).toBe(1);

				await hibernatingActor.dispose();
			});

			test("closing connection during hibernation", async (c) => {
				const { client } = await setupDriverTest(c, driverTestConfig);

				// Create actor with first connection
				const conn1 = client.hibernationActor.getOrCreate().connect();

				// Initial RPC call
				await conn1.ping();

				// Get connection ID
				const connectionIds = await conn1.getConnectionIds();
				expect(connectionIds.length).toBe(1);
				const conn1Id = connectionIds[0];

				// Trigger sleep
				await conn1.triggerSleep();

				// Wait for actor to hibernate
				await waitFor(
					driverTestConfig,
					HIBERNATION_SLEEP_TIMEOUT + 100,
				);

				// Disconnect first connection while actor is sleeping
				await conn1.dispose();

				// Wait a bit for disconnection to be processed
				await waitFor(driverTestConfig, 250);

				// Create second connection to verify first connection disconnected
				const conn2 = client.hibernationActor.getOrCreate().connect();

				// Poll until the replacement connection becomes visible after hibernation wake and disconnect cleanup.
				await vi.waitFor(
					async () => {
						const newConnectionIds = await conn2.getConnectionIds();
						expect(newConnectionIds.length).toBe(1);
						expect(newConnectionIds[0]).not.toBe(conn1Id);
					},
					{
						timeout: 5000,
						interval: 100,
					},
				);

				// Verify onDisconnect was called for the first connection
				const lifecycle = await conn2.getConnLifecycleCounts();
				expect(lifecycle.disconnectCount).toBe(0); // Only for conn2, not conn1

				// Clean up
				await conn2.dispose();
			});

			test("messages sent on a hibernating connection during onSleep resolve after wake", async (c) => {
				const { client } = await setupDriverTest(c, driverTestConfig);

				for (const delayMs of [0, 100, 400]) {
					const connection = client.hibernationSleepWindowActor
						.getOrCreate([`sleep-window-${delayMs}`])
						.connect();

					// Poll until the connection handshake finishes because connect() has no ready promise.
					await vi.waitFor(
						async () => {
							expect(connection.isConnected).toBe(true);
						},
						{
							timeout: CONNECTION_READY_TIMEOUT_MS,
							interval: 100,
						},
					);

					const sleepingPromise = new Promise<void>((resolve) => {
						connection.once("sleeping", () => {
							resolve();
						});
					});

					await connection.triggerSleep();
					await sleepingPromise;

					if (delayMs > 0) {
						await waitFor(driverTestConfig, delayMs);
					}

					const duringSleepPromise = connection.getActorCounts();
					duringSleepPromise.catch(() => {});

					const result = await Promise.race([
						duringSleepPromise
							.then((counts) => ({
								tag: "resolved" as const,
								counts,
							}))
							.catch((error) => ({
								tag: "rejected" as const,
								error:
									error instanceof Error
										? error.message
										: String(error),
							})),
						(async () => {
							await waitFor(driverTestConfig, 3000);
							return { tag: "timed_out" as const };
						})(),
					]);

					expect(result.tag).toBe("resolved");
					if (result.tag === "resolved") {
						expect(result.counts.sleepCount).toBe(1);
						expect(result.counts.wakeCount).toBe(2);
					}

					await connection.dispose();
				}
			});
		},
	);
});
