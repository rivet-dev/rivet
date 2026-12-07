import { workflow } from "@rivet-dev/workflows";

const orderProcessor = workflow({
  options: {
    name: "Order Processor", // Shown instead of the registry key
    icon: "cart-shopping",   // Overrides the workflow icon
  },
  run: async (ctx) => {
    await ctx.step("process-order", async () => {
      // ...
    });
  },
});
