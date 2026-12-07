import { actor, UserError } from "rivetkit";

interface ConnParams {
	authToken: string;
}

interface Caller {
	userId: string;
}

// Replace this with your auth provider or session store.
async function verifyToken(token: string): Promise<Caller | null> {
	return token.length > 0 ? { userId: "user-123" } : null;
}

// Resolve the caller, or reject the connection.
async function identify(params: ConnParams): Promise<Caller> {
	const caller = await verifyToken(params.authToken);
	if (!caller) {
		throw new UserError("Invalid token", { code: "invalid_token" });
	}
	return caller;
}

export const chatRoom = actor({
	// The caller for each live connection, keyed by connection ID
	createVars: () => ({ callers: new Map<string, Caller>() }),

	// Runs before the connection is usable. Throwing rejects it.
	onBeforeConnect: async (_c, params: ConnParams) => {
		await identify(params);
	},

	// Record who the caller is so actions can read it
	onConnect: async (c, conn) => {
		c.vars.callers.set(conn.id, await identify(conn.params));
	},

	onDisconnect: (c, conn) => {
		c.vars.callers.delete(conn.id);
	},

	actions: {
		whoAmI: (c) => c.vars.callers.get(c.conn.id)?.userId,
	},
});
