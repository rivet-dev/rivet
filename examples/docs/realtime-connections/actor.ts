import { actor, setup } from "rivetkit";

interface UserStatus {
  userId: string;
  online: boolean;
  lastSeen: number;
}

export const chatRoom = actor({
  // Track users in memory, keyed by connection ID
  createVars: () => ({ users: new Map<string, UserStatus>() }),

  onConnect: (c, conn) => {
    // Add the user to the room's user list
    const userId = "user-" + Math.random().toString(36).slice(2, 11);
    c.vars.users.set(conn.id, { userId, online: true, lastSeen: Date.now() });

    // Tell everyone connected that a user joined
    c.broadcast("userJoined", { userId, timestamp: Date.now() });
  },

  onDisconnect: (c, conn) => {
    c.vars.users.delete(conn.id);
  },

  actions: {
    listUsers: (c) => [...c.vars.users.values()],
  },
});

export const registry = setup({ use: { chatRoom } });
