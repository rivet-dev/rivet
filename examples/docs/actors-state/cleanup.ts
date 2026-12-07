import { actor } from "rivetkit";

const poller = actor({
  // Start a per-Actor timer on every start
  createVars: () => {
    const vars = {
      ticks: 0,
      timer: undefined as ReturnType<typeof setInterval> | undefined,
    };
    vars.timer = setInterval(() => vars.ticks++, 5000);
    return vars;
  },

  // Clear it before the Actor sleeps or is destroyed
  onSleep: (c) => clearInterval(c.vars.timer),
  onDestroy: (c) => clearInterval(c.vars.timer),

  actions: {
    ticks: (c) => c.vars.ticks,
  },
});
