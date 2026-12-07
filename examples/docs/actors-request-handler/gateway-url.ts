import { createClient } from "rivetkit/client";
import type { registry } from "./quickstart/index";

const client = createClient<typeof registry>("http://localhost:6420");
const echo = client.echo.getOrCreate(["demo"]);

// The URL carries routing and auth in its query string, so edit it with URL
const gatewayUrl = await echo.getGatewayUrl();

// HTTP: add /request/{path}
const httpUrl = new URL(gatewayUrl);
httpUrl.pathname += "/request/hello";
const response = await fetch(httpUrl);
console.log(await response.json());

// WebSocket: switch to ws:// or wss:// and add /websocket/{path}
const wsUrl = new URL(gatewayUrl);
wsUrl.protocol = wsUrl.protocol === "https:" ? "wss:" : "ws:";
wsUrl.pathname += "/websocket/";
const ws = new WebSocket(wsUrl);
ws.addEventListener("open", () => ws.send("hi"));
