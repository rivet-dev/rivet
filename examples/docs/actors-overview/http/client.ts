import { createClient } from "rivetkit/client";
import type { registry } from "./actors";

const client = createClient<typeof registry>("http://localhost:6420");
const echo = client.echo.getOrCreate(["demo"]);

// HTTP: .fetch() takes the same arguments as the standard fetch()
const response = await echo.fetch("/hello", { method: "POST" });
console.log(await response.json()); // { method: "POST", path: "/hello" }

// WebSocket: .webSocket() returns a standard WebSocket
const ws = await echo.webSocket("/");
ws.addEventListener("open", () => ws.send("hi"));
ws.addEventListener("message", (event: MessageEvent) => console.log(event.data)); // "hi"
