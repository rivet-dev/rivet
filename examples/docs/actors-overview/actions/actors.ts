import { actor, setup } from "rivetkit";

export const counter = actor({
	vars: { count: 0 },
	actions: {
		increment: (c, amount: number) => (c.vars.count += amount),
		getCount: (c) => c.vars.count,
	},
});

export const registry = setup({ use: { counter } });
