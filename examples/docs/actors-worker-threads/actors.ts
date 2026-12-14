import { actor } from "rivetkit";

export const counter = actor({
	vars: { count: 0 },
	actions: {
		increment: (c) => ++c.vars.count,
	},
});
