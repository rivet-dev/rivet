import { createClient } from "rivetkit/client";
import type { registry } from "./actor";

const client = createClient<typeof registry>();

// connect() opens a live connection, which runs onConnect on the Actor.
const room = client.chatRoom.getOrCreate(["lobby"]).connect();

room.on("userJoined", (event: { userId: string; timestamp: number }) => {
  console.log("joined:", event.userId);
});

console.log(await room.listUsers());
