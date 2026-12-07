import { createClient } from "rivetkit/client";
import type { registry } from "./actor";

const client = createClient<typeof registry>();
const chat = client.chatActor.getOrCreate(["lobby"]);

// webSocket() returns a standard WebSocket connected to onWebSocket.
const ws = await chat.webSocket("/");
ws.addEventListener("open", () => ws.send("hello"));
ws.addEventListener("message", (event: MessageEvent) => console.log(event.data));
