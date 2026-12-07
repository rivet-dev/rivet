import { actor } from "rivetkit";

const room = actor({
  // Build live objects on every start. They cannot be saved, so they live in vars.
  createVars: () => ({
    messages: [] as string[],
    events: new EventTarget(),
  }),

  actions: {
    send: (c, text: string) => {
      c.vars.messages.push(text);
      c.vars.events.dispatchEvent(new CustomEvent("message", { detail: text }));
    }
  }
});
