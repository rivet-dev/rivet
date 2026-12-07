import { actor, setup } from "rivetkit";

export const reports = actor({
	onCreate: async (c) => {
		await c.cron.set({
			name: "daily-report",
			// 09:00 every day
			expression: "0 9 * * *",
			action: "sendReport",
			args: ["sales"],
			timezone: "America/Los_Angeles",
		});
	},
	actions: {
		sendReport: async (c, team: string) => {
			await fetch(`https://api.example.com/reports/${team}/send`, {
				method: "POST",
			});
		},
	},
});

export const registry = setup({ use: { reports } });
