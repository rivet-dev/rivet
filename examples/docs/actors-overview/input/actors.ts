import { actor, setup } from "rivetkit";
import { db } from "rivetkit/db";

export const game = actor({
	db: db({
		onMigrate: async (db) => {
			await db.execute(
				"CREATE TABLE IF NOT EXISTS game (id INTEGER PRIMARY KEY CHECK (id = 1), mode TEXT NOT NULL)",
			);
		},
	}),
	// Input only reaches onCreate, so save what you need
	onCreate: async (c, input: { mode: string }) => {
		await c.db.execute("INSERT INTO game (id, mode) VALUES (1, ?)", input.mode);
	},
	actions: {
		getMode: async (c) => {
			const [{ mode }] = await c.db.execute<{ mode: string }>("SELECT mode FROM game WHERE id = 1");
			return mode;
		},
	},
});

export const registry = setup({ use: { game } });
