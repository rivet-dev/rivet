import { afterEach, describe, expect, it, vi } from "vitest";
import { ClientConfigSchema } from "@/client/config";
import { RemoteEngineControlClient } from "@/engine-client/mod";
import { decodeCborCompat } from "@/serde";

const actorResponse = {
	actor: {
		actor_id: "actor-1",
		name: "counter",
		key: "/key",
		create_ts: 1,
	},
	created: true,
};

function createDriver() {
	const requests: Array<{ url: string; body: Record<string, unknown> }> = [];
	const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
		const request = input as Request;
		const text = await request.text();
		requests.push({
			url: request.url,
			body: text ? JSON.parse(text) : {},
		});
		return new Response(JSON.stringify(actorResponse), {
			status: 200,
			headers: { "content-type": "application/json" },
		});
	});
	vi.stubGlobal("fetch", fetchMock);

	const config = ClientConfigSchema.parse({
		endpoint: "http://example.test",
		namespace: "default",
		token: "default",
		disableMetadataLookup: true,
	});
	const driver = new RemoteEngineControlClient(config);
	return { driver, requests };
}

afterEach(() => {
	vi.unstubAllGlobals();
});

describe("create input encoding", () => {
	for (const input of [0, false, "", null] as const) {
		it(`passes ${JSON.stringify(input)} through getOrCreateWithKey`, async () => {
			const { driver, requests } = createDriver();
			await driver.getOrCreateWithKey({
				name: "counter",
				key: ["key"],
				input,
			});
			expect(requests).toHaveLength(1);
			const encoded = requests[0].body.input;
			expect(encoded).toEqual(expect.any(String));
			const decoded = decodeCborCompat(
				new Uint8Array(Buffer.from(encoded as string, "base64")),
			);
			expect(decoded).toEqual(input);
		});

		it(`passes ${JSON.stringify(input)} through createActor`, async () => {
			const { driver, requests } = createDriver();
			await driver.createActor({
				name: "counter",
				key: ["key"],
				input,
			});
			expect(requests).toHaveLength(1);
			const encoded = requests[0].body.input;
			expect(encoded).toEqual(expect.any(String));
			const decoded = decodeCborCompat(
				new Uint8Array(Buffer.from(encoded as string, "base64")),
			);
			expect(decoded).toEqual(input);
		});
	}

	it("omits input when it is undefined", async () => {
		const { driver, requests } = createDriver();
		await driver.getOrCreateWithKey({ name: "counter", key: ["key"] });
		expect(requests[0].body.input).toBeUndefined();
	});
});
