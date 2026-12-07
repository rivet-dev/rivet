import { actor, setup, UserError } from "rivetkit";

export const user = actor({
	vars: { username: "" },
	actions: {
		updateUsername: (c, username: string) => {
			if (username.length < 3) {
				throw new UserError("Username too short", {
					code: "username_too_short",
					metadata: { minLength: 3, actual: username.length },
				});
			}
			c.vars.username = username;
		},
	},
});

export const registry = setup({ use: { user } });
