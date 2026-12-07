import { actor, setup } from "rivetkit";

export const chatRoom = actor({
	// Per-connection data, keyed by connection ID
	createVars: () => ({ users: new Map<string, { userId: string }>() }),

	// Params are passed from the client when it connects
	onConnect: (c, conn) => {
		const params = conn.params as { userId: string };
		c.vars.users.set(conn.id, { userId: params.userId });
	},
	onDisconnect: (c, conn) => {
		c.vars.users.delete(conn.id);
	},

	actions: {
		// c.conn is the caller's connection
		whoAmI: (c) => c.vars.users.get(c.conn.id),
		// c.conns is every connection
		notifyOthers: (c, text: string) => {
			for (const conn of c.conns.values()) {
				if (conn !== c.conn) conn.send("notification", { text });
			}
		},
	},
});

export const registry = setup({ use: { chatRoom } });
