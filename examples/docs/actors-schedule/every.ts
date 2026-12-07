import { actor, setup } from "rivetkit";
import { db } from "rivetkit/db";

export const presence = actor({
	db: db({
		onMigrate: async (db) => {
			await db.execute(`
				CREATE TABLE IF NOT EXISTS members (
					user_id TEXT PRIMARY KEY,
					last_seen INTEGER NOT NULL
				)
			`);
		},
	}),
	onCreate: async (c) => {
		await c.cron.every({
			name: "sweep-presence",
			interval: 15_000,
			action: "sweep",
		});
	},
	actions: {
		heartbeat: async (c, userId: string) => {
			await c.db.execute(
				"INSERT INTO members (user_id, last_seen) VALUES (?, ?) ON CONFLICT (user_id) DO UPDATE SET last_seen = excluded.last_seen",
				userId,
				Date.now(),
			);
		},
		sweep: async (c) => {
			// Remove members with no heartbeat in the last minute
			await c.db.execute(
				"DELETE FROM members WHERE last_seen < ?",
				Date.now() - 60_000,
			);
		},
	},
});

export const registry = setup({ use: { presence } });
