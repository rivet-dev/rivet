import { createClient } from "rivetkit/client";
import type { registry } from "./actors";

const client = createClient<typeof registry>();
const counter = client.counter.getOrCreate(["my-counter"]);

// Each action call returns the action's result.
await counter.increment(5);
console.log(await counter.getCount()); // 5
