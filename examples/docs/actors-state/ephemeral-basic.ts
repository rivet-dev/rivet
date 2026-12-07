import { actor } from "rivetkit";

const counter = actor({
  // Initial in-memory state, copied fresh each time the Actor starts
  vars: { count: 0, lastAccessedAt: 0 },

  actions: {
    increment: (c) => {
      c.vars.lastAccessedAt = Date.now();
      return ++c.vars.count;
    },

    getLastAccessed: (c) => c.vars.lastAccessedAt,
  },
});
