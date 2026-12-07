import { actor, setup } from "rivetkit";

export const reminders = actor({
	actions: {
		remindAt: async (c, text: string, time: string) => {
			// `time` is an ISO date such as "2026-12-01T09:00:00Z"
			return await c.schedule.at(Date.parse(time), "sendReminder", text);
		},
		sendReminder: async (c, text: string) => {
			await fetch("https://api.example.com/notify", {
				method: "POST",
				body: JSON.stringify({ user: c.key[0], text }),
			});
		},
	},
});

export const registry = setup({ use: { reminders } });
