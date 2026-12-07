import { ActorError, createClient } from "rivetkit/client";
import type { registry } from "./actors";

const client = createClient<typeof registry>();

try {
	await client.user.getOrCreate(["ada"]).updateUsername("ab");
} catch (error) {
	if (error instanceof ActorError) {
		console.log(error.code); // "username_too_short"
		console.log(error.metadata); // { minLength: 3, actual: 2 }
	}
}
