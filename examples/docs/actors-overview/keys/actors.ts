import { actor, setup } from "rivetkit";

export const chatRoom = actor({
	actions: {
		// Read the key inside the Actor with c.key
		getRoomInfo: (c) => ({ org: c.key[0], room: c.key[1] }),
	},
});

export const registry = setup({ use: { chatRoom } });
