import { actor, setup } from "rivetkit";
import { db } from "rivetkit/db";

// One Actor per generated app, with its own SQLite database for the files an
// agent writes. Apps never share storage.
export const app = actor({
	db: db({
		onMigrate: async (db) => {
			await db.execute(
				"CREATE TABLE IF NOT EXISTS files (path TEXT PRIMARY KEY, content TEXT NOT NULL)",
			);
		},
	}),
	actions: {
		writeFile: async (c, path: string, content: string) => {
			await c.db.execute(
				"INSERT INTO files (path, content) VALUES (?, ?) ON CONFLICT (path) DO UPDATE SET content = excluded.content",
				path,
				content,
			);
		},
		readFile: async (c, path: string) => {
			const [file] = await c.db.execute<{ content: string }>(
				"SELECT content FROM files WHERE path = ?",
				path,
			);
			return file?.content ?? null;
		},
	},
});

export const registry = setup({ use: { app } });
registry.start();
