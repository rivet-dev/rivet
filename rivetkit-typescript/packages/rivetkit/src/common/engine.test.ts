import { describe, expect, it } from "vitest";
import { isLocalEngineEndpoint } from "./engine";

describe("isLocalEngineEndpoint", () => {
	it("treats localhost and *.localhost as local", () => {
		expect(isLocalEngineEndpoint("http://localhost:6420")).toBe(true);
		expect(isLocalEngineEndpoint("http://App.LocalHost:6420")).toBe(true);
		expect(isLocalEngineEndpoint("http://app.localhost:6420")).toBe(true);
		expect(isLocalEngineEndpoint("http://127.0.0.1:6420")).toBe(true);
	});

	it("rejects non-local engine hosts", () => {
		expect(isLocalEngineEndpoint("http://localhost.example:6420")).toBe(false);
		expect(isLocalEngineEndpoint("https://api.rivet.dev")).toBe(false);
		expect(isLocalEngineEndpoint("not-a-url")).toBe(false);
	});
});