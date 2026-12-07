import { actor, setup } from "rivetkit";

export const reports = actor({
	actions: {
		sendReport: async (c, team: string) => {
			await fetch(`https://api.example.com/reports/${team}/send`, {
				method: "POST",
			});
		},

		moveReport: async (c, expression: string) => {
			// Same name, so this updates the existing job
			await c.cron.set({
				name: "daily-report",
				expression,
				action: "sendReport",
				args: ["sales"],
				timezone: "America/Los_Angeles",
			});
		},
		getReport: async (c) => {
			// { name, kind, action, args, nextRunAt, lastRunAt, ... }, or `undefined`
			return await c.cron.get("daily-report");
		},
		listJobs: async (c) => {
			return await c.cron.list();
		},
		stopReport: async (c) => {
			// `false` if no job has this name
			return await c.cron.delete("daily-report");
		},
	},
});

export const registry = setup({ use: { reports } });
