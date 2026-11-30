import { createClient } from "rivetkit/client";
import { expect, test } from "vitest";

const path = "/items";
const requestInit = { method: "GET", cache: "force-cache" } as const;
const request = new Request("http://actor/items", requestInit);

test.each([
	["no-store", path, { cache: "no-store" }],
	["force-cache", request, undefined],
	["reload", request, { cache: "reload" }],
	["force-cache", request, { cache: undefined }],
	["default", path, undefined],
] as const)("forwards %s to the gateway fetch", async (expected, input, init) => {
	const client = createClient({
		endpoint: "http://gateway.test",
		disableMetadataLookup: true,
		fetch: async (url, options) =>
			new Response(new Request(url, options).cache),
	});
	const handle = client.getForId("counter", "actor-id");
	const response = await handle.fetch(input, init);
	expect(await response.text()).toBe(expected);
});
