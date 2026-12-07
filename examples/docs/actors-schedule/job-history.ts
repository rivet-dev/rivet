import { actor, setup } from "rivetkit";

export const reports = actor({
	actions: {
		sendReport: async (c, team: string) => {
			await fetch(`https://api.example.com/reports/${team}/send`, {
				method: "POST",
			});
		},

		failedReports: async (c) => {
			// Newest first. `limit` defaults to 20.
			const runs = await c.cron.history("daily-report", { limit: 50 });
			return runs.filter((run) => run.result === "error");
		},
	},
});

export const registry = setup({ use: { reports } });
