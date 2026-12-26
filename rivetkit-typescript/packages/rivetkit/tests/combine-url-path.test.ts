import { describe, expect, it } from "vitest";
import { combineUrlPath } from "@/utils";

describe("combineUrlPath", () => {
	it("keeps question marks inside query values", () => {
		expect(
			combineUrlPath(
				"http://localhost:6420",
				"/search?next=https://example.com/docs?page=2&filter=open",
			),
		).toBe(
			"http://localhost:6420/search?next=https://example.com/docs?page=2&filter=open",
		);
	});

	it("appends query parameters after a query value containing ?", () => {
		expect(
			combineUrlPath(
				"https://api.example.com/base",
				"/actors?next=https://example.com?a=1",
				{ namespace: "prod" },
			),
		).toBe(
			"https://api.example.com/base/actors?next=https://example.com?a=1&namespace=prod",
		);
	});

	it("does not collapse double slashes inside a path", () => {
		expect(
			combineUrlPath("https://api.example.com/base", "/v1//items"),
		).toBe("https://api.example.com/base/v1//items");
	});

	it("joins base and relative paths with one slash", () => {
		expect(combineUrlPath("https://api.example.com/base/", "/items")).toBe(
			"https://api.example.com/base/items",
		);
		expect(combineUrlPath("https://api.example.com/base", "items")).toBe(
			"https://api.example.com/base/items",
		);
	});

	it("encodes appended query parameter values", () => {
		expect(
			combineUrlPath("https://api.example.com", "/search?q=rust", {
				cursor: "a b&c=d",
			}),
		).toBe("https://api.example.com/search?q=rust&cursor=a%20b%26c%3Dd");
	});
});
