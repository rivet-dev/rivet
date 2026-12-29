import { logger } from "./log";
import type { ConfiguredRegistry } from "./native";
import type {
	CancellationTokenHandle,
	CoreRuntime,
	RegistryHandle,
} from "./runtime";

/** Opens the runtime's stream, which calls `callback` until `token` is cancelled. */
type Subscribe<T> = (
	runtime: CoreRuntime,
	registry: RegistryHandle,
	callback: (value: T) => void,
	token: CancellationTokenHandle,
) => void;

/**
 * Fans one native value stream out to any number of listeners. It holds the native
 * subscription only while a listener is registered and the registry is configured.
 */
export class NativeSubscription<T> {
	readonly #name: string;
	readonly #subscribe: Subscribe<T>;
	readonly #listeners = new Set<(value: T) => void>();
	#configured?: ConfiguredRegistry;
	#token?: CancellationTokenHandle;
	#last?: { value: T };

	/** `name` identifies the stream in logs, such as `node key`. */
	constructor(name: string, subscribe: Subscribe<T>) {
		this.#name = name;
		this.#subscribe = subscribe;
	}

	/** Supplies the registry to stream from. Listeners may already be waiting. */
	attach(configured: ConfiguredRegistry): void {
		this.#configured = configured;
		try {
			this.#sync();
		} catch (error) {
			logger().error(
				{ error },
				`failed to subscribe to the ${this.#name}`,
			);
		}
	}

	/** Calls `callback` with the latest value and every later one until unsubscribed. */
	listen(callback: (value: T) => void): () => void {
		// Wrap so the same callback can subscribe twice and unsubscribe independently.
		const listener = (value: T) => callback(value);
		this.#listeners.add(listener);
		this.#sync();

		// Start late listeners from the stream, not a direct read, which could see a
		// change the stream coalesced away and never corrects.
		const last = this.#last;
		if (last !== undefined) {
			queueMicrotask(() => {
				if (this.#listeners.has(listener)) {
					this.#deliver(listener, last.value);
				}
			});
		}

		return () => {
			this.#listeners.delete(listener);
			this.#sync();
		};
	}

	/** Holds one native subscription while any listener is registered. */
	#sync(): void {
		if (!this.#configured) return;
		const { runtime, registry } = this.#configured;
		const token = this.#token;

		if (this.#listeners.size === 0) {
			if (token !== undefined) {
				this.#token = undefined;
				this.#last = undefined;
				runtime.cancelCancellationToken(token);
			}
			return;
		}
		if (token !== undefined) return;

		const nextToken = runtime.createCancellationToken();
		const onValue = (value: T) => {
			// Drop calls still queued from a released subscription.
			if (this.#token !== nextToken) return;
			this.#last = { value };
			// Iterate a copy so listeners added by a callback are not called twice.
			for (const listener of [...this.#listeners]) {
				this.#deliver(listener, value);
			}
		};
		this.#token = nextToken;
		try {
			this.#subscribe(runtime, registry, onValue, nextToken);
		} catch (error) {
			this.#token = undefined;
			throw error;
		}
	}

	#deliver(listener: (value: T) => void, value: T): void {
		try {
			listener(value);
		} catch (error) {
			logger().error({ error }, `${this.#name} listener threw`);
		}
	}
}
