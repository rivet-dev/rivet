import type { Hono, Context as HonoContext } from "hono";
import type { ActorKey, Encoding, UniversalWebSocket } from "@/actor/mod";
import type { ActorQuery } from "@/client/query";
import type { IssuedToken, IssueTokenOptions } from "@/client/auth";
import type { RegistryConfig } from "@/registry/config";
import type { GetUpgradeWebSocket } from "@/utils";

export type GatewayTarget = { directId: string } | ActorQuery;

export interface GatewayRequestOptions {
	skipReadyWait?: boolean;
}

export function shouldSkipReadyWait(
	options: GatewayRequestOptions = {},
): boolean {
	return options.skipReadyWait === true;
}

/**
 * A request the client has already serialized, such as an action call or a
 * queue send. The driver sends its bytes as they are. Wrapping them in a
 * `Request` made the driver read its own body back through a stream, and
 * building that `Request` and reading it back was about a sixth of an action
 * call's client CPU. Reading it with `arrayBuffer()` instead would still pay
 * for building the `Request`, about 40% of that cost.
 */
export interface SerializedGatewayRequest {
	kind: "serialized";
	/** Absolute URL on the actor, such as `http://actor/action/increment`. */
	url: string;
	method: string;
	headers: Record<string, string>;
	body?: string | Uint8Array;
	signal?: AbortSignal;
}

export type GatewayRequest = Request | SerializedGatewayRequest;

/**
 * Set on a driver whose `sendRequest` also takes a
 * `SerializedGatewayRequest`. Only the built-in engine client sets it, so a
 * driver passed to `createClientWithDriver` keeps getting a `Request`.
 */
export const ACCEPTS_SERIALIZED_GATEWAY_REQUEST = Symbol(
	"rivetkit.acceptsSerializedGatewayRequest",
);

export interface SerializedGatewayRequestDriver {
	[ACCEPTS_SERIALIZED_GATEWAY_REQUEST]: true;
	sendRequest(
		target: GatewayTarget,
		actorRequest: GatewayRequest,
		options?: GatewayRequestOptions,
	): Promise<Response>;
}

/**
 * Sends a serialized call through `driver`: as it is when the driver accepts
 * it, else as the `Request` the client built before.
 */
export function sendSerializedGatewayRequest(
	driver: EngineControlClient,
	target: GatewayTarget,
	request: SerializedGatewayRequest,
	options?: GatewayRequestOptions,
): Promise<Response> {
	if (ACCEPTS_SERIALIZED_GATEWAY_REQUEST in driver) {
		return (driver as SerializedGatewayRequestDriver).sendRequest(
			target,
			request,
			options,
		);
	}
	return driver.sendRequest(
		target,
		new Request(request.url, {
			method: request.method,
			headers: request.headers,
			// The client's encoders never return a view of a SharedArrayBuffer,
			// the one kind of Uint8Array the DOM's body type rules out.
			body: request.body as RequestInit["body"],
			credentials: "include",
			signal: request.signal,
		}),
		options,
	);
}

export interface EngineControlClient {
	issueToken(options: IssueTokenOptions): Promise<IssuedToken>;
	getForId(input: GetForIdInput): Promise<ActorOutput | undefined>;
	getWithKey(input: GetWithKeyInput): Promise<ActorOutput | undefined>;
	getOrCreateWithKey(input: GetOrCreateWithKeyInput): Promise<ActorOutput>;
	createActor(input: CreateInput): Promise<ActorOutput>;
	/** Forks the actor `actorId` into a new actor of the same name, started on a copy of its database. */
	forkActor(input: ForkInput): Promise<ActorOutput>;
	listActors(input: ListActorsInput): Promise<ActorOutput[]>;

	sendRequest(
		target: GatewayTarget,
		actorRequest: Request,
		options?: GatewayRequestOptions,
	): Promise<Response>;
	openWebSocket(
		path: string,
		target: GatewayTarget,
		encoding: Encoding,
		params: unknown,
		options?: GatewayRequestOptions,
	): Promise<UniversalWebSocket>;
	/** Refresh a credential rejected during this WebSocket handshake, if supported. */
	refreshAuthToken?(ws: UniversalWebSocket): Promise<boolean>;
	proxyRequest(
		c: HonoContext,
		actorRequest: Request,
		actorId: string,
	): Promise<Response>;
	proxyWebSocket(
		c: HonoContext,
		path: string,
		actorId: string,
		encoding: Encoding,
		params: unknown,
	): Promise<Response>;
	buildGatewayUrl(
		target: GatewayTarget,
		options?: GatewayRequestOptions,
	): Promise<string>;
	displayInformation(): RuntimeDisplayInformation;
	extraStartupLog?: () => Record<string, unknown>;
	modifyRuntimeRouter?: (config: RegistryConfig, router: Hono) => void;
	setGetUpgradeWebSocket(getUpgradeWebSocket: GetUpgradeWebSocket): void;
	shutdown?(): void;

	/**
	 * Test-only helper that simulates an abrupt actor crash.
	 */
	hardCrashActor?(actorId: string): Promise<void>;
}

export interface RuntimeDisplayInformation {
	properties: Record<string, string>;
}

export interface GetForIdInput {
	c?: HonoContext | undefined;
	name: string;
	actorId: string;
}

export interface GetWithKeyInput {
	c?: HonoContext | undefined;
	name: string;
	key: ActorKey;
}

export interface GetOrCreateWithKeyInput {
	c?: HonoContext | undefined;
	name: string;
	key: ActorKey;
	input?: unknown;
	region?: string;
	/** Overrides the client's configured pool name for this actor. */
	poolName?: string;
}

export interface CreateInput {
	c?: HonoContext | undefined;
	name: string;
	key: ActorKey;
	input?: unknown;
	region?: string;
	/** Overrides the client's configured pool name for this actor. */
	poolName?: string;
}

export interface ForkInput {
	c?: HonoContext | undefined;
	/** The source actor. */
	actorId: string;
	/** The new actor's key; omitted for a keyless actor. */
	key?: ActorKey;
	/** The fork input, given to the new actor's `onFork` hook. */
	input?: unknown;
}

export interface ListActorsInput {
	c?: HonoContext | undefined;
	name: string;
	key?: string;
	includeDestroyed?: boolean;
}

export interface ActorOutput {
	actorId: string;
	name: string;
	key: ActorKey;
	createTs?: number;
	startTs?: number | null;
	connectableTs?: number | null;
	sleepTs?: number | null;
	destroyTs?: number | null;
	error?: unknown;
}
