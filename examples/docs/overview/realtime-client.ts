import { createClient } from "rivetkit/client";
import type { registry } from "./realtime";

const client = createClient<typeof registry>();

// A connection is a live WebSocket to one Actor.
const ada = client.user.getOrCreate(["ada"]).connect();

ada.on("noteAdded", (text: string) => console.log("note added:", text));

await ada.addNote("ship it");
