import { createClient } from "rivetkit/client";
import type { registry } from "./actors";

const client = createClient<typeof registry>();

// createWithInput is used only if this call creates the Actor
const game = client.game.getOrCreate(["game-1"], {
	createWithInput: { mode: "ranked" },
});
console.log(await game.getMode()); // "ranked"
