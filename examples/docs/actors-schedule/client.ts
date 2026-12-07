import { createClient } from "rivetkit/client";
import type { registry } from "./reminders";

const client = createClient<typeof registry>("http://localhost:6420");
const reminders = client.reminders.getOrCreate(["user-123"]);

// `sendReminder` runs in 10 minutes, even if the Actor sleeps until then
const id = await reminders.remind("Stand-up starts now", 10);
console.log(await reminders.getReminder(id));
