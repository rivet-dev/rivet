import { createClient } from "rivetkit/client";
import type { registry } from "./actions";

const client = createClient<typeof registry>();
const ada = client.user.getOrCreate(["ada"]);

// The first call starts the Actor with the key `ada`.
await ada.addNote("ship it");
console.log(await ada.notes());
