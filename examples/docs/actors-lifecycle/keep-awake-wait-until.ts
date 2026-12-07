import { actor } from "rivetkit";

const chat = actor({
  actions: {
    // The Actor cannot go to sleep until the reply is ready.
    reply: (c, prompt: string) => c.keepAwake(generateReply(prompt)),

    // Returns at once and does not keep the Actor awake. If the Actor
    // starts to sleep first, shutdown waits for the upload to finish.
    track: (c, event: string) => {
      c.waitUntil(uploadEvent(event));
    },
  },
});

declare function generateReply(prompt: string): Promise<string>;
declare function uploadEvent(event: string): Promise<void>;
