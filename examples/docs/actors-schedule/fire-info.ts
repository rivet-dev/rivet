import { actor, setup, UserError } from "rivetkit";

export const reports = actor({
	onCreate: async (c) => {
		await c.cron.set({
			name: "daily-report",
			expression: "0 9 * * *",
			action: "sendReport",
			args: ["sales"],
		});
	},
	actions: {
		sendReport: async (c, team: string) => {
			// Set when a schedule runs the action, never when a client calls it
			const fire = c.scheduledFire;
			if (!fire) {
				throw new UserError("Only the schedule sends this report");
			}
			await fetch(`https://api.example.com/reports/${team}/send`, {
				method: "POST",
				body: JSON.stringify({
					job: fire.name,
					lateByMs: fire.firedAt - fire.scheduledAt,
				}),
			});
		},
	},
});

export const registry = setup({ use: { reports } });
