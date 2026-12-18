import { expect, test, vi } from "vitest";
import { ClientConfigSchema } from "../src/client/config";
import { rawHttpFetch } from "../src/client/raw-utils";
import {
	HEADER_CONN_PARAMS,
	WS_PROTOCOL_CONN_PARAMS,
} from "../src/common/actor-router-consts";
import { buildWebSocketProtocols } from "../src/engine-client/actor-websocket-client";
import type { EngineControlClient } from "../src/engine-client/driver";

const paramsCases = [undefined, false, 0, "", null, true, { token: "control" }];

test.each(
	paramsCases,
)("raw HTTP preserves connection params %j", async (params) => {
	const sendRequest = vi
		.fn<EngineControlClient["sendRequest"]>()
		.mockResolvedValue(new Response());
	await rawHttpFetch(
		{ sendRequest } as EngineControlClient,
		{ directId: "actor-id" },
		params,
		"/echo",
	);
	expect(sendRequest.mock.calls[0][1].headers.get(HEADER_CONN_PARAMS)).toBe(
		params === undefined ? null : JSON.stringify(params),
	);
});

test.each(paramsCases)("WebSocket preserves connection params %j", (params) => {
	const protocols = buildWebSocketProtocols(
		ClientConfigSchema.parse({ endpoint: "http://localhost:6420" }),
		"bare",
		params,
	);
	expect(
		protocols.find((protocol) =>
			protocol.startsWith(WS_PROTOCOL_CONN_PARAMS),
		),
	).toBe(
		params === undefined
			? undefined
			: `${WS_PROTOCOL_CONN_PARAMS}${encodeURIComponent(JSON.stringify(params))}`,
	);
});
