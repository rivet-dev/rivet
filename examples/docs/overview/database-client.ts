import { createClient } from "rivetkit/client";
import type { registry } from "./database";

const client = createClient<typeof registry>();
const researcher = client.agentDb.getOrCreate(["researcher"]);

// The agent designs its own tables, then queries them.
await researcher.query("CREATE TABLE IF NOT EXISTS sources (url TEXT PRIMARY KEY, summary TEXT)");
await researcher.query("INSERT OR REPLACE INTO sources VALUES ('https://example.com', 'A sample page')");
console.log(await researcher.query("SELECT * FROM sources"));
