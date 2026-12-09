import { describe, expect, test } from "vitest";
import { ActorConnRaw, CONNECT_SYMBOL } from "@/client/actor-conn";
import { ACTOR_CONNS_SYMBOL, type ClientRaw } from "@/client/client";
import type { EngineControlClient } from "@/engine-client/driver";

type Listener = (ev: Record<string, unknown>) => void;

function fakeSocket() {
	const listeners = new Map<string, Listener>();
	return {
		listeners,
		socket: {
			readyState: 1,
			addEventListener: (type: string, listener: Listener) =>
				listeners.set(type, listener),
			send: () => {},
			close: () =>
				listeners.get("close")?.({
					code: 1000,
					reason: "",
					wasClean: true,
				}),
		},
		init() {
			listeners.get("message")?.({
				data: JSON.stringify({
					body: {
						tag: "Init",
						val: { actorId: "actor-id", connectionId: "conn-id" },
					},
				}),
			});
		},
		closeWith(code: number, reason: string) {
			listeners.get("close")?.({ code, reason, wasClean: true });
		},
	};
}

const tick = (ms = 0) => new Promise((resolve) => setTimeout(resolve, ms));

describe("ActorConn close handling", () => {
	test("a subscription refused with auth.forbidden stops the connection instead of reconnecting", async () => {
		let opens = 0;
		const sockets: ReturnType<typeof fakeSocket>[] = [];
		const driver = {
			openWebSocket: async () => {
				opens += 1;
				const s = fakeSocket();
				sockets.push(s);
				return s.socket;
			},
		} as unknown as EngineControlClient;
		const client = {
			[ACTOR_CONNS_SYMBOL]: new Set(),
		} as unknown as ClientRaw;
		const conn = new ActorConnRaw(
			client,
			driver,
			undefined,
			undefined,
			"json",
			{ getForId: { name: "test", actorId: "actor-id" } },
		);
		const errors: string[] = [];
		conn.onError((e) => errors.push(`${e.group}.${e.code}`));
		const statuses: string[] = [];
		conn.onStatusChange((status) => statuses.push(status));

		conn[CONNECT_SYMBOL]();
		await tick();
		sockets[0].init();
		await tick();
		expect(conn.connStatus).toBe("connected");

		// What the core sends when `canSubscribe` returns false.
		sockets[0].closeWith(1011, "auth.forbidden");
		await tick(600); // longer than the first reconnect backoff (250 ms)

		expect(opens).toBe(1);
		expect(conn.connStatus).toBe("idle");
		expect(errors).toEqual(["auth.forbidden"]);
		await conn.dispose();
	});

	test("an ordinary close of a connected socket still reconnects", async () => {
		let opens = 0;
		const sockets: ReturnType<typeof fakeSocket>[] = [];
		const driver = {
			openWebSocket: async () => {
				opens += 1;
				const s = fakeSocket();
				sockets.push(s);
				return s.socket;
			},
		} as unknown as EngineControlClient;
		const client = {
			[ACTOR_CONNS_SYMBOL]: new Set(),
		} as unknown as ClientRaw;
		const conn = new ActorConnRaw(
			client,
			driver,
			undefined,
			undefined,
			"json",
			{ getForId: { name: "test", actorId: "actor-id" } },
		);
		conn.onError(() => {});

		conn[CONNECT_SYMBOL]();
		await tick();
		sockets[0].init();
		await tick();

		sockets[0].closeWith(1006, "");
		await tick(600);

		expect(opens).toBeGreaterThan(1);
		await conn.dispose();
	});
});
