import { createClient } from "rivetkit/client";
import type { registry } from "./actors";

const client = createClient<typeof registry>();

// Events need a live connection
const room = client.chatRoom.getOrCreate(["general"]).connect();
room.on("newMessage", (message) => console.log(message.text));

await room.sendMessage("hello");
