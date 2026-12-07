import { createClient } from "rivetkit/client";
import type { registry } from "./app";

const client = createClient<typeof registry>();

// Each app the agent builds gets its own Actor, keyed by the app's id.
const todoApp = client.app.getOrCreate(["todo-app"]);

await todoApp.writeFile("index.html", "<h1>My todos</h1>");
console.log(await todoApp.readFile("index.html"));
