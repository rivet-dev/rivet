import { actor, setup } from "rivetkit";

export const reminders = actor({
	actions: {
		remind: async (c, text: string, minutes: number) => {
			return await c.schedule.after(minutes * 60_000, "sendReminder", text);
		},
		sendReminder: async (c, text: string) => {
			await fetch("https://api.example.com/notify", {
				method: "POST",
				body: JSON.stringify({ user: c.key[0], text }),
			});
		},
		getReminder: async (c, id: string) => {
			// { id, action, args, runAt }, or `undefined` once it has run
			return await c.schedule.get(id);
		},
		listReminders: async (c) => {
			return await c.schedule.list();
		},
		cancelReminder: async (c, id: string) => {
			// `false` if the schedule already ran or does not exist
			return await c.schedule.cancel(id);
		},
	},
});

export const registry = setup({ use: { reminders } });
