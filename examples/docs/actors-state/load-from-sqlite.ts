import { actor } from "rivetkit";
import { db } from "rivetkit/db";

const leaderboard = actor({
  db: db({
    onMigrate: async (db) => {
      await db.execute(`
        CREATE TABLE IF NOT EXISTS scores (
          player TEXT PRIMARY KEY,
          score INTEGER NOT NULL
        );
      `);
    },
  }),

  // Load the table into memory on every start
  createVars: async (c): Promise<{ scores: Map<string, number> }> => {
    const rows = await c.db.execute<{ player: string; score: number }>(
      "SELECT player, score FROM scores",
    );
    return { scores: new Map(rows.map((r) => [r.player, r.score])) };
  },

  actions: {
    // Hot reads come from memory
    top: (c) => [...c.vars.scores].sort((a, b) => b[1] - a[1]).slice(0, 10),

    // Writes go to SQLite too, so a restart loses nothing
    record: async (c, player: string, score: number) => {
      c.vars.scores.set(player, score);
      await c.db.execute(
        "INSERT INTO scores (player, score) VALUES (?, ?) ON CONFLICT(player) DO UPDATE SET score = excluded.score",
        player,
        score,
      );
    },
  },
});
