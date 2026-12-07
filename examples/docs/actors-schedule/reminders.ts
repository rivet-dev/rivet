import { actor, setup } from "rivetkit";

export const reminders = actor({
	actions: {
		remind: async (c, text: string, minutes: number) => {
			// Returns the schedule ID
			return await c.schedule.after(minutes * 60_000, "sendReminder", text);
		},
		sendReminder: async (c, text: string) => {
			await fetch("https://api.example.com/notify", {
				method: "POST",
				body: JSON.stringify({ user: c.key[0], text }),
			});
		},
		getReminder: async (c, id: string) => {
			return await c.schedule.get(id);
		},
	},
});

export const registry = setup({ use: { reminders } });
