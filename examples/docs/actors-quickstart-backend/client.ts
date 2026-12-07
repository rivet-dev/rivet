import { createClient } from "rivetkit/client";
import type { registry } from "./index";

// Importing the registry type makes every action call fully typed.
const client = createClient<typeof registry>("http://localhost:6420");

// Get the counter Actor for the key "my-counter", creating it on first use.
// Every call with this key reaches the same Actor, from any process.
const counter = client.counter.getOrCreate(["my-counter"]);

// Call an action and get its return value.
const count = await counter.increment(3);
console.log("New count:", count);

// Open a live connection to receive the Actor's events.
const connection = counter.connect();
connection.on("newCount", (newCount: number) => {
	console.log("Count changed:", newCount);
});

// Actions also work over the connection.
await connection.increment(1);
