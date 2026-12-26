import { describe, expect, it } from "vitest";
import type {
	OtlpExportTraceServiceRequestJson,
	Traces,
	TracesDriver,
} from "../src/index.js";
import { createTraces } from "../src/traces.js";

class MemoryDriver implements TracesDriver {
	protected data = new Map<string, Uint8Array>();

	protected hex(key: Uint8Array): string {
		return Buffer.from(key).toString("hex");
	}

	async get(key: Uint8Array): Promise<Uint8Array | null> {
		return this.data.get(this.hex(key)) ?? null;
	}

	async set(key: Uint8Array, value: Uint8Array): Promise<void> {
		this.data.set(this.hex(key), value);
	}

	async delete(key: Uint8Array): Promise<void> {
		this.data.delete(this.hex(key));
	}

	async deletePrefix(prefix: Uint8Array): Promise<void> {
		const prefixHex = this.hex(prefix);
		for (const key of [...this.data.keys()]) {
			if (key.startsWith(prefixHex)) this.data.delete(key);
		}
	}

	async list(prefix: Uint8Array) {
		const prefixHex = this.hex(prefix);
		return [...this.data.entries()]
			.filter(([key]) => key.startsWith(prefixHex))
			.sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
			.map(([key, value]) => ({
				key: Buffer.from(key, "hex"),
				value,
			}));
	}

	async listRange(
		start: Uint8Array,
		end: Uint8Array,
		options?: { reverse?: boolean; limit?: number },
	) {
		const startHex = this.hex(start);
		const endHex = this.hex(end);
		let entries = [...this.data.entries()]
			.filter(([key]) => key >= startHex && key < endHex)
			.sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
		if (options?.reverse) entries = entries.reverse();
		if (options?.limit !== undefined) {
			entries = entries.slice(0, options.limit);
		}
		return entries.map(([key, value]) => ({
			key: Buffer.from(key, "hex"),
			value,
		}));
	}

	async batch(
		writes: Array<{ key: Uint8Array; value: Uint8Array }>,
	): Promise<void> {
		for (const write of writes) {
			await this.set(write.key, write.value);
		}
	}

	get chunkCount(): number {
		return this.data.size;
	}
}

class RacingDriver extends MemoryDriver {
	private setStartedResolve!: () => void;
	private setRelease!: () => void;
	private listStartedResolve!: () => void;
	private listRelease!: () => void;
	readonly setStarted = new Promise<void>((resolve) => {
		this.setStartedResolve = resolve;
	});
	readonly listStarted = new Promise<void>((resolve) => {
		this.listStartedResolve = resolve;
	});
	private blockSet = false;
	private blockList = false;

	blockNextSet(): void {
		this.blockSet = true;
	}

	blockNextListRange(): void {
		this.blockList = true;
	}

	releaseSet(): void {
		this.setRelease();
	}

	releaseList(): void {
		this.listRelease();
	}

	override async set(key: Uint8Array, value: Uint8Array): Promise<void> {
		if (this.blockSet) {
			this.blockSet = false;
			const release = new Promise<void>((resolve) => {
				this.setRelease = resolve;
			});
			this.setStartedResolve();
			await release;
		}
		return super.set(key, value);
	}

	override async listRange(
		start: Uint8Array,
		end: Uint8Array,
		options?: { reverse?: boolean; limit?: number },
	) {
		if (this.blockList && !options?.reverse) {
			this.blockList = false;
			const snapshot = await super.listRange(start, end, options);
			const release = new Promise<void>((resolve) => {
				this.listRelease = resolve;
			});
			this.listStartedResolve();
			await release;
			return snapshot;
		}
		return super.listRange(start, end, options);
	}
}

function spansOf(
	result: OtlpExportTraceServiceRequestJson,
): NonNullable<
	NonNullable<
		OtlpExportTraceServiceRequestJson["resourceSpans"][number]["scopeSpans"][number]["spans"]
	>
> {
	return result.resourceSpans.flatMap((resourceSpan) =>
		resourceSpan.scopeSpans.flatMap((scopeSpan) => scopeSpan.spans),
	);
}

function delay(ms: number): Promise<void> {
	return new Promise((resolve) => setTimeout(resolve, ms));
}

describe("readRange across chunk boundaries", () => {
	it("includes a span that starts before the range and ends inside it", async () => {
		const driver = new MemoryDriver();
		const traces = createTraces({ driver, bucketSizeSec: 3600 });

		const early = traces.startSpan("early-span");
		await delay(20);
		traces.endSpan(early);

		const handle = traces.startSpan("crossing-span");
		traces.setAttributes(handle, { phase: "before" });
		traces.emitEvent(handle, "before-range-event");
		await delay(60);
		const rangeStart = Date.now();
		await delay(60);
		traces.setAttributes(handle, { phase: "after" });
		traces.endSpan(handle);
		const rangeEnd = Date.now() + 1000;

		await traces.flush();
		expect(driver.chunkCount).toBe(1);

		const spans = spansOf(
			(
				await traces.readRange({
					startMs: rangeStart,
					endMs: rangeEnd,
					limit: 10,
				})
			).otlp,
		);

		expect(spans.map((span) => span.name)).toEqual(["crossing-span"]);
		const span = spans[0];
		expect(span.attributes).toEqual([
			{ key: "phase", value: { stringValue: "after" } },
		]);
		expect(span.events?.map((event) => event.name)).toEqual([
			"before-range-event",
		]);
		expect(span.endTimeUnixNano).toBeDefined();
	});

	it("includes a span carried over from a previously flushed chunk", async () => {
		const driver = new MemoryDriver();
		const traces = createTraces({ driver, bucketSizeSec: 3600 });

		const handle = traces.startSpan("long-span");
		traces.setAttributes(handle, { attempt: 1 });
		await traces.flush();

		await delay(60);
		const rangeStart = Date.now();
		await delay(60);
		traces.endSpan(handle);
		const rangeEnd = Date.now() + 1000;
		await traces.flush();

		const spans = spansOf(
			(
				await traces.readRange({
					startMs: rangeStart,
					endMs: rangeEnd,
					limit: 10,
				})
			).otlp,
		);

		expect(spans.map((span) => span.name)).toEqual(["long-span"]);
		expect(spans[0].attributes).toEqual([
			{ key: "attempt", value: { intValue: "1" } },
		]);
	});
});

describe("readRange during concurrent writes", () => {
	it("keeps a chunk that finishes flushing while the range is listed", async () => {
		const driver = new RacingDriver();
		const traces: Traces<OtlpExportTraceServiceRequestJson> = createTraces({
			driver,
			bucketSizeSec: 3600,
		});
		const handle = traces.startSpan("racing-span");
		traces.setAttributes(handle, { ok: true });
		traces.endSpan(handle);

		driver.blockNextSet();
		const flush = traces.flush();
		await driver.setStarted;

		driver.blockNextListRange();
		const now = Date.now();
		const read = traces.readRange({
			startMs: now - 3_600_000,
			endMs: now + 3_600_000,
			limit: 10,
		});
		await driver.listStarted;
		driver.releaseSet();
		await flush;
		driver.releaseList();

		const result = await read;
		expect(spansOf(result.otlp).map((span) => span.name)).toEqual([
			"racing-span",
		]);
	});
});
