import { describe, expect, it } from "vitest";
import { ClientConfigSchema } from "@/client/config";

describe("endpoint credential encoding", () => {
	it("reports invalid namespace percent-encoding as a validation issue", () => {
		const result = ClientConfigSchema.safeParse({
			endpoint: "https://%ZZ:token@api.example.com",
		});

		expect(result.success).toBe(false);
		if (!result.success) {
			expect(result.error.issues).toEqual([
				expect.objectContaining({
					message: "endpoint namespace has invalid percent-encoding",
					path: ["endpoint"],
				}),
			]);
		}
	});

	it("reports invalid token percent-encoding as a validation issue", () => {
		const result = ClientConfigSchema.safeParse({
			endpoint: "https://namespace:%E0%A4%A@api.example.com",
		});

		expect(result.success).toBe(false);
		if (!result.success) {
			expect(result.error.issues).toEqual([
				expect.objectContaining({
					message: "endpoint token has invalid percent-encoding",
					path: ["endpoint"],
				}),
			]);
		}
	});

	it("decodes valid percent-encoded credentials", () => {
		const result = ClientConfigSchema.safeParse({
			endpoint: "https://team%2D1:tok%2B2@api.example.com",
		});

		expect(result.success).toBe(true);
		if (result.success) {
			expect(result.data.endpoint).toBe("https://api.example.com/");
			expect(result.data.namespace).toBe("team-1");
			expect(result.data.token).toBe("tok+2");
		}
	});
});
