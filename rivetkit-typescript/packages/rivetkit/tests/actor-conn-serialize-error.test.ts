import { describe, expect, test } from "vitest";
import { ActorConnRaw, CONNECT_SYMBOL } from "@/client/actor-conn";
import { ACTOR_CONNS_SYMBOL } from "@/client/client";
import {
	CURRENT_VERSION as CLIENT_PROTOCOL_CURRENT_VERSION,
	CLIENT_PROTOCOL_TO_CLIENT,
} from "@/common/client-protocol-versioned";
import {
	type ToClient as ToClientJson,
	ToClientSchema,
} from "@/common/client-protocol-zod";
import type { Encoding } from "@/common/encoding";
import type { EngineControlClient } from "@/engine-client/driver";
import { encodeCborCompat, serializeWithEncoding } from "@/serde";
import { bufferToArrayBuffer } from "@/utils";

class FakeWebSocket {
	readyState = 1;
	sent: Array<string | Uint8Array> = [];
	#listeners = new Map<string, Set<(event: any) => void>>();
	throwOnSend?: Error;
	#listenersReadyResolve?: () => void;
	listenersReady = new Promise<void>((resolve) => {
		this.#listenersReadyResolve = resolve;
	});

	addEventListener(type: string, listener: (event: any) => void) {
		let set = this.#listeners.get(type);
		if (!set) {
			set = new Set();
			this.#listeners.set(type, set);
		}
		set.add(listener);
		if (type === "message") {
			this.#listenersReadyResolve?.();
		}
	}

	removeEventListener(type: string, listener: (event: any) => void) {
		this.#listeners.get(type)?.delete(listener);
	}

	send(data: string | Uint8Array) {
		if (this.throwOnSend) {
			throw this.throwOnSend;
		}
		this.sent.push(data);
	}

	close(code = 1000, reason = "") {
		if (this.readyState === 3) return;
		this.readyState = 3;
		this.emit("close", { code, reason, wasClean: true });
	}

	emit(type: string, event: any) {
		for (const listener of this.#listeners.get(type) ?? []) {
			listener(event);
		}
	}
}

function encodeServerInit(encoding: Encoding): string | Uint8Array {
	const init = {
		body: {
			tag: "Init" as const,
			val: {
				actorId: "actor-1",
				connectionId: "conn-1",
			},
		},
	};
	return serializeWithEncoding(
		encoding,
		init,
		CLIENT_PROTOCOL_TO_CLIENT,
		CLIENT_PROTOCOL_CURRENT_VERSION,
		ToClientSchema,
		(msg): ToClientJson => msg as ToClientJson,
		(msg) => msg as any,
	);
}

function encodeServerActionResponse(
	encoding: Encoding,
	id: bigint,
	output: unknown,
): string | Uint8Array {
	const response = {
		body: {
			tag: "ActionResponse" as const,
			val: { id, output },
		},
	};
	return serializeWithEncoding(
		encoding,
		response,
		CLIENT_PROTOCOL_TO_CLIENT,
		CLIENT_PROTOCOL_CURRENT_VERSION,
		ToClientSchema,
		(msg): ToClientJson => msg as ToClientJson,
		(msg) => ({
			body: {
				tag: "ActionResponse" as const,
				val: {
					id: msg.body.val.id,
					output: bufferToArrayBuffer(
						encodeCborCompat(msg.body.val.output as any),
					),
				},
			},
		}),
	);
}

function createConn(encoding: Encoding) {
	const ws = new FakeWebSocket();
	const driver = {
		openWebSocket: async () => ws,
	} as unknown as EngineControlClient;

	const conn = new ActorConnRaw(
		{ [ACTOR_CONNS_SYMBOL]: new Set() } as any,
		driver,
		undefined,
		undefined,
		encoding,
		{ getForId: { actorId: "actor-1" } },
	);
	return { conn, ws };
}

describe("ActorConnRaw serialization errors (#6095)", () => {
	test.each<Encoding>([
		"cbor",
		"json",
		"bare",
	])("rejects unencodable circular argument immediately on %s without stalling later actions", async (encoding) => {
		const { conn, ws } = createConn(encoding);
		conn[CONNECT_SYMBOL]();
		await ws.listenersReady;
		ws.emit("open", {});
		ws.emit("message", { data: encodeServerInit(encoding) });
		await conn.ready;

		const circular: Record<string, unknown> = {};
		circular.self = circular;

		await expect(
			conn.action({ name: "echo", args: [circular] }),
		).rejects.toThrow();
		expect(ws.sent).toHaveLength(0);

		// Subsequent valid action still sends and resolves on the same connection
		const okPromise = conn.action<string[], string>({
			name: "echo",
			args: ["hi"],
		});
		expect(ws.sent).toHaveLength(1);
		ws.emit("message", {
			data: encodeServerActionResponse(encoding, 1n, "hi"),
		});
		await expect(okPromise).resolves.toBe("hi");

		await conn.dispose();
	});

	test("rejects function argument immediately on cbor and bare", async () => {
		for (const encoding of ["cbor", "bare"] as const) {
			const { conn, ws } = createConn(encoding);
			conn[CONNECT_SYMBOL]();
			await ws.listenersReady;
			ws.emit("open", {});
			ws.emit("message", { data: encodeServerInit(encoding) });
			await conn.ready;

			await expect(
				conn.action({ name: "echo", args: [() => {}] }),
			).rejects.toThrow(/function/i);
			expect(ws.sent).toHaveLength(0);

			await conn.dispose();
		}
	});

	test("rejects queued unencodable argument when connection opens", async () => {
		const { conn, ws } = createConn("cbor");
		conn[CONNECT_SYMBOL]();
		await ws.listenersReady;

		const badPromise = conn.action({ name: "echo", args: [() => {}] });
		expect(ws.sent).toHaveLength(0);

		ws.emit("open", {});
		ws.emit("message", { data: encodeServerInit("cbor") });
		await conn.ready;

		await expect(badPromise).rejects.toThrow(/function/i);
		expect(ws.sent).toHaveLength(0);

		await conn.dispose();
	});

	test("still queues action when websocket.send throws", async () => {
		const { conn, ws } = createConn("json");
		conn[CONNECT_SYMBOL]();
		await ws.listenersReady;
		ws.emit("open", {});
		ws.emit("message", { data: encodeServerInit("json") });
		await conn.ready;

		ws.throwOnSend = new Error("socket closed");

		const status = await Promise.race([
			conn.action({ name: "echo", args: ["ok"] }).then(
				() => "resolved",
				() => "rejected",
			),
			new Promise<string>((resolve) =>
				setTimeout(() => resolve("queued"), 50),
			),
		]);

		expect(status).toBe("queued");

		await conn.dispose();
	});
});
