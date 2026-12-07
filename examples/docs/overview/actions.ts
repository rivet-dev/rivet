import { actor, setup } from "rivetkit";
import { db } from "rivetkit/db";

// Every `user` Actor has its own SQLite database, and it is the database's
// only writer.
export const user = actor({
	db: db({
		onMigrate: async (db) => {
			await db.execute(
				"CREATE TABLE IF NOT EXISTS notes (id INTEGER PRIMARY KEY, text TEXT NOT NULL)",
			);
		},
	}),
	actions: {
		addNote: async (c, text: string) => {
			await c.db.execute("INSERT INTO notes (text) VALUES (?)", text);
		},
		notes: async (c) =>
			await c.db.execute<{ id: number; text: string }>("SELECT id, text FROM notes"),
	},
});

export const registry = setup({ use: { user } });
registry.start();
