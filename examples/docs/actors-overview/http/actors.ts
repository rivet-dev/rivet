import { actor, setup } from "rivetkit";

export const echo = actor({
	// HTTP: a standard Request in, a standard Response out
	onRequest: (c, request) => {
		const url = new URL(request.url);
		return Response.json({ method: request.method, path: url.pathname });
	},
	// WebSocket: a standard WebSocket that echoes every message
	onWebSocket: (c, websocket) => {
		websocket.addEventListener("message", (event) => {
			websocket.send(event.data as string);
		});
	},
	actions: {},
});

export const registry = setup({ use: { echo } });
registry.start();
