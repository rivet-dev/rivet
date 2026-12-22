import { afterEach, expect, test, vi } from "vitest";
import { loadNapiRuntime } from "@/registry/napi-runtime";

type Report = NodeJS.ProcessReport & { excludeNetwork: boolean };
const report = process.report as Report;
const initialExcludeNetwork = report.excludeNetwork;

const seen = vi.hoisted(() => ({ excludeNetwork: undefined as unknown }));

// The factory runs when the addon module is evaluated, which is where the
// NAPI-RS generated `isMusl()` calls `process.report.getReport()`.
vi.mock("@rivetkit/rivetkit-napi", () => {
	seen.excludeNetwork = (process.report as Report).excludeNetwork;
	return {};
});

afterEach(() => {
	report.excludeNetwork = initialExcludeNetwork;
});

test("excludes network info from process reports while loading the addon", async () => {
	report.excludeNetwork = false;
	await loadNapiRuntime();
	expect(seen.excludeNetwork).toBe(true);
	expect(report.excludeNetwork).toBe(false);
});

test("preserves excludeNetwork across concurrent loads", async () => {
	report.excludeNetwork = false;
	const [first, second] = await Promise.all([
		loadNapiRuntime(),
		loadNapiRuntime(),
	]);
	expect(report.excludeNetwork).toBe(false);
	expect(first.bindings).toBe(second.bindings);
	expect(first.runtime).not.toBe(second.runtime);

	report.excludeNetwork = true;
	await Promise.all([loadNapiRuntime(), loadNapiRuntime()]);
	expect(report.excludeNetwork).toBe(true);
});

test("restores excludeNetwork and clears in-flight state when addon load fails", async () => {
	vi.resetModules();
	vi.doMock("@rivetkit/rivetkit-napi", () => {
		throw new Error("simulated addon load failure");
	});
	const { loadNapiRuntime: loadFailing } = await import(
		"@/registry/napi-runtime"
	);

	report.excludeNetwork = false;
	const results = await Promise.allSettled([loadFailing(), loadFailing()]);
	expect(results.every((r) => r.status === "rejected")).toBe(true);
	expect(report.excludeNetwork).toBe(false);

	// Subsequent load after a failure should retry cleanly.
	let loadedAfterRetry = false;
	vi.doMock("@rivetkit/rivetkit-napi", () => {
		loadedAfterRetry = (process.report as Report).excludeNetwork === true;
		return {};
	});
	await loadFailing();
	expect(loadedAfterRetry).toBe(true);
	expect(report.excludeNetwork).toBe(false);
});
