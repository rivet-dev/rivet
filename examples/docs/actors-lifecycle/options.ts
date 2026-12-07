import { actor } from "rivetkit";

const myActor = actor({
  options: {
    // Idle time before the Actor starts to sleep.
    sleepTimeout: 30_000,
    // Shutdown window for sleep and destroy.
    sleepGracePeriod: 15_000,
    // Time limits for startup hooks.
    onMigrateTimeout: 30_000,
    createVarsTimeout: 5_000,
  },

  actions: { /* ... */ },
});
