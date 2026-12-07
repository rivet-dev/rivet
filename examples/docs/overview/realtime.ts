import { actor, event, setup } from "rivetkit";
import { db } from "rivetkit/db";

export const user = actor({
	db: db({
		onMigrate: async (db) => {
			await db.execute(
				"CREATE TABLE IF NOT EXISTS notes (id INTEGER PRIMARY KEY, text TEXT NOT NULL)",
			);
		},
	}),
	events: {
		noteAdded: event<string>(),
	},
	actions: {
		addNote: async (c, text: string) => {
			await c.db.execute("INSERT INTO notes (text) VALUES (?)", text);
			// Every connected client receives the event.
			c.broadcast("noteAdded", text);
		},
	},
});

export const registry = setup({ use: { user } });
registry.start();
