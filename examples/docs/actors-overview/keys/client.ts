import { createClient } from "rivetkit/client";
import type { registry } from "./actors";

const client = createClient<typeof registry>();

// Compound key: [org, room]. Every call with this key reaches the same Actor.
const room = client.chatRoom.getOrCreate(["org-acme", "general"]);
console.log(await room.getRoomInfo()); // { org: "org-acme", room: "general" }
