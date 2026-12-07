import { actor, setup } from "rivetkit";
import { db } from "rivetkit/db";

// Every agent gets its own SQLite database. SQL the agent writes reaches only
// this Actor's database, never another agent's.
export const agentDb = actor({
	db: db(),
	actions: {
		query: async (c, sql: string) => await c.db.execute(sql),
	},
});

export const registry = setup({ use: { agentDb } });
registry.start();
