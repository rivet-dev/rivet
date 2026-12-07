import { actor, setup } from "rivetkit";
import { db } from "rivetkit/db";

// An Actor definition. Rivet runs one Actor per key, so every counter key
// ("my-counter", "user-42", ...) gets its own Actor with its own database.
export const counter = actor({
	// Each Actor has its own SQLite database.
	db: db({
		// onMigrate runs when the Actor starts, before any action, to set up its tables.
		onMigrate: async (db) => {
			await db.execute(
				"CREATE TABLE IF NOT EXISTS counter (id INTEGER PRIMARY KEY CHECK (id = 1), count INTEGER NOT NULL)",
			);
			await db.execute("INSERT OR IGNORE INTO counter (id, count) VALUES (1, 0)");
		},
	}),

	// Actions are the functions clients and other Actors call.
	actions: {
		increment: async (c, x: number) => {
			// One statement reads and writes the count, so concurrent calls never lose an update.
			const [{ count }] = await c.db.execute<{ count: number }>(
				"UPDATE counter SET count = count + ? WHERE id = 1 RETURNING count",
				x,
			);

			// Push the new count to every connected client.
			c.broadcast("newCount", count);

			// The return value goes back to the caller.
			return count;
		},
	},
});

// The registry lists every Actor your app serves.
export const registry = setup({
	use: { counter },
});

// Start serving Actors from this process.
registry.start();
