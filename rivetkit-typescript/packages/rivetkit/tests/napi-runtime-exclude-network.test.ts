import { expect, test, vi } from "vitest";
import { loadNapiRuntime } from "@/registry/napi-runtime";

type Report = NodeJS.ProcessReport & { excludeNetwork: boolean };
const report = process.report as Report;

const seen = vi.hoisted(() => ({ excludeNetwork: undefined as unknown }));

// The factory runs when the addon module is evaluated, which is where the
// NAPI-RS generated `isMusl()` calls `process.report.getReport()`.
vi.mock("@rivetkit/rivetkit-napi", () => {
	seen.excludeNetwork = (process.report as Report).excludeNetwork;
	return {};
});

test("excludes network info from process reports while loading the addon", async () => {
	report.excludeNetwork = false;
	await loadNapiRuntime();
	expect(seen.excludeNetwork).toBe(true);
	expect(report.excludeNetwork).toBe(false);
});
