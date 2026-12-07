import { actor, event, setup } from "rivetkit";

export const chatRoom = actor({
	events: {
		newMessage: event<{ text: string }>(),
	},
	actions: {
		sendMessage: (c, text: string) => {
			// Send to every connected client
			c.broadcast("newMessage", { text });
		},
	},
});

export const registry = setup({ use: { chatRoom } });
