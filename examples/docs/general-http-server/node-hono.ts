import { serve } from "@hono/node-server";
import { Hono } from "hono";
import { registry } from "./registry.ts";

registry.start();

const app = new Hono();
app.get("/health", () => registry.routes.health());
app.get("/metrics", (c) => registry.routes.prometheusMetrics(c.req.raw));

serve({ fetch: app.fetch, port: 3000 });
