import { setup } from "rivetkit";
import { counter } from "./actors.ts";

export const registry = setup({
	use: { counter },
	workerThreads: {
		maxThreads: 32,
		maxActorsPerThread: 8,
	},
});
