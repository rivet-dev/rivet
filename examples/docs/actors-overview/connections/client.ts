import { createClient } from "rivetkit/client";
import type { registry } from "./actors";

const client = createClient<typeof registry>();

// Params reach onConnect as conn.params
const room = client.chatRoom.getOrCreate(["general"]).connect({ userId: "ada" });
room.on("notification", (message: { text: string }) => console.log(message.text));

console.log(await room.whoAmI()); // { userId: "ada" }
await room.notifyOthers("ada joined");
