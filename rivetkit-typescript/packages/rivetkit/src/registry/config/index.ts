import { z } from "zod";
import { getRunMetadata } from "@/actor/config";
import type { AnyActorDefinition } from "@/actor/definition";
import {
	buildEngineEndpoint,
	ENGINE_HOST,
	ENGINE_PORT,
	isLocalEngineEndpoint,
} from "@/common/engine";
import { type Logger, LogLevelSchema } from "@/common/log";
import { VERSION } from "@/utils";
import { tryParseEndpoint } from "@/utils/endpoint-parser";
import {
	getRivetEndpoint,
	getRivetEngine,
	getRivetkitRuntime,
	getRivetNamespace,
	getRivetRunEngine,
	getRivetRunEngineHost,
	getRivetRunEnginePort,
	getRivetRunEngineVersion,
	getRivetRunServices,
	getRivetToken,
	isDev,
} from "@/utils/env-vars";
import { EnvoyConfigSchema } from "./envoy";
import {
	ConfigurePoolSchema,
	DEFAULT_SERVERLESS_MAX_START_PAYLOAD_BYTES,
	ServerlessConfigSchema,
} from "./serverless";

export const ActorsSchema = z.record(
	z.string(),
	z.custom<AnyActorDefinition>(),
);
export type RegistryActors = z.infer<typeof ActorsSchema>;

export const RuntimeKindSchema = z.enum(["auto", "native", "wasm"]);
export type RuntimeKind = z.infer<typeof RuntimeKindSchema>;
export type WasmRuntimeBindings = typeof import("@rivetkit/rivetkit-wasm");
export type WasmRuntimeInitInput = Parameters<
	WasmRuntimeBindings["default"]
>[0];
export const SqliteBackendSchema = z.enum(["local", "remote"]);
export type SqliteBackend = z.infer<typeof SqliteBackendSchema>;

export const TestConfigSchema = z.object({
	enabled: z.boolean().optional().default(false),
	sqliteBackend: SqliteBackendSchema.optional(),
});
export type TestConfig = z.infer<typeof TestConfigSchema>;

export const WasmRuntimeConfigSchema = z.object({
	bindings: z.custom<WasmRuntimeBindings>().optional(),
	initInput: z.custom<WasmRuntimeInitInput>().optional(),
});
export type WasmRuntimeConfig = z.infer<typeof WasmRuntimeConfigSchema>;

const MAX_U32 = 0xffff_ffff;

/** Setting it runs actor JavaScript on worker threads; leaving it out keeps every actor on the main thread. */
export const WorkerThreadsConfigSchema = z
	.object({
		/**
		 * Module every worker thread imports, as a file URL or absolute path.
		 * Importing it must call `setup()` and must not start a server.
		 * Defaults to the file that calls `setup()`.
		 */
		entrypoint: z
			.union([z.string().min(1), z.instanceof(URL)])
			.transform((entrypoint) =>
				typeof entrypoint === "string" ? entrypoint : entrypoint.href,
			)
			.optional(),
		/**
		 * Most actors on one worker thread, counting actors that are starting
		 * or stopping. An actor that blocks its thread delays at most
		 * `maxActorsPerThread - 1` others, at any load. `1` gives every actor
		 * its own thread; larger values use less memory per actor.
		 */
		maxActorsPerThread: z.number().int().positive().max(MAX_U32),
		/**
		 * Most worker threads of this registry. It holds at most
		 * `maxThreads * maxActorsPerThread` awake actors; a start beyond that
		 * is refused and logged as `actor.worker_threads_full`. Defaults to half
		 * the process memory limit divided by 64 MiB, rounded down to a minimum of one.
		 */
		maxThreads: z.number().int().positive().max(MAX_U32).optional(),
	})
	.strict();
export type WorkerThreadsConfig = z.output<typeof WorkerThreadsConfigSchema>;

export const SqliteConfigSchema = z
	.union([
		SqliteBackendSchema,
		z.object({
			backend: SqliteBackendSchema,
		}),
	])
	.optional()
	.transform((config) => {
		if (config === undefined) return undefined;
		if (typeof config === "string") return { backend: config };
		return config;
	});
export type SqliteConfig = z.infer<typeof SqliteConfigSchema>;

// TODO: Add sane defaults for NODE_ENV=development
export const RegistryConfigSchema = z
	.object({
		// MARK: Actors
		use: z.record(z.string(), z.custom<AnyActorDefinition>()),

		// TODO: Find a better way of passing around the test config
		/**
		 * Test configuration.
		 *
		 * DO NOT MANUALLY ENABLE. THIS IS USED INTERNALLY.
		 * @internal
		 **/
		test: TestConfigSchema.optional().default({ enabled: false }),

		// MARK: Networking
		/** @experimental */
		maxIncomingMessageSize: z.number().optional().default(65_536),

		/** @experimental */
		maxOutgoingMessageSize: z.number().optional().default(1_048_576),

		// MARK: Runtime
		/**
		 * @experimental
		 *
		 * Runtime binding to use for RivetKit core.
		 * */
		runtime: RuntimeKindSchema.optional().transform((val, ctx) => {
			const rawRuntime = val ?? getRivetkitRuntime();
			if (rawRuntime === undefined) {
				return "auto";
			}

			const parsed = RuntimeKindSchema.safeParse(rawRuntime);
			if (!parsed.success) {
				ctx.addIssue({
					code: "custom",
					message:
						"RIVETKIT_RUNTIME must be one of auto, native, or wasm",
				});
				return "auto";
			}

			return parsed.data;
		}),

		/**
		 * @experimental
		 *
		 * WebAssembly runtime configuration.
		 * */
		wasm: WasmRuntimeConfigSchema.optional().default(() => ({})),

		/**
		 * @experimental
		 *
		 * Runs actor JavaScript on worker threads instead of the main thread,
		 * at most `maxActorsPerThread` actors per thread. Leave it out to run
		 * every actor on the main thread. Requires the native runtime on
		 * Node.js or Bun.
		 * */
		workerThreads: WorkerThreadsConfigSchema.optional(),

		/**
		 * @experimental
		 *
		 * SQLite backend selection.
		 * */
		sqlite: SqliteConfigSchema,

		/**
		 * @experimental
		 *
		 * Disable welcome message.
		 * */
		noWelcome: z.boolean().optional().default(false),

		/**
		 * @experimental
		 * */
		logging: z
			.object({
				baseLogger: z.custom<Logger>().optional(),
				level: LogLevelSchema.optional(),
			})
			.optional()
			.default(() => ({})),

		// MARK: Routing
		// // This is a function to allow for lazy configuration of upgradeWebSocket on the
		// // fly. This is required since the dependencies that upgradeWebSocket
		// // (specifically Node.js) can sometimes only be specified after the router is
		// // created or must be imported async using `await import(...)`
		// getUpgradeWebSocket: z.custom<GetUpgradeWebSocket>().optional(),

		// MARK: Node Configuration
		/**
		 * Endpoint to connect to for Rivet Engine.
		 *
		 * Supports URL auth syntax for namespace and token:
		 * - `https://namespace:token@api.rivet.dev`
		 * - `https://namespace@api.rivet.dev`
		 *
		 * Can also be set via RIVET_ENDPOINT environment variables.
		 */
		endpoint: z
			.string()
			.optional()
			.transform((val) => val ?? getRivetEngine() ?? getRivetEndpoint()),
		token: z
			.string()
			.optional()
			.transform((val) => val ?? getRivetToken()),
		namespace: z
			.string()
			.optional()
			.transform((val) => val ?? getRivetNamespace()),
		headers: z.record(z.string(), z.string()).optional().default({}),

		// MARK: Client
		// TODO:
		// client: ClientConfigSchema.optional(),

		// MARK: Local HTTP
		/**
		 * Directory to serve static files from.
		 *
		 * When set, the local RivetKit server will serve static files from this
		 * directory. This is used by `registry.start()` to serve a frontend
		 * alongside the actor API.
		 */
		staticDir: z.string().optional(),
		/**
		 * @experimental
		 *
		 * Base path for the local RivetKit API. This is used to prefix all routes.
		 * For example, if the base path is `/foo`, then the route `/actors`
		 * will be available at `/foo/actors`.
		 */
		httpBasePath: z.string().optional().default("/"),
		/**
		 * @experimental
		 *
		 * What port to run the local HTTP server on.
		 */
		httpPort: z.number().optional().default(6421),
		/**
		 * @experimental
		 *
		 * What host to bind the local HTTP server to.
		 */
		httpHost: z.string().optional(),

		// MARK: Engine
		/**
		 * @experimental
		 *
		 * Starts the full Rust engine process locally.
		 */
		startEngine: z.boolean().default(() => getRivetRunEngine()),
		/**
		 * @experimental
		 *
		 * Host to bind the spawned local engine process to.
		 */
		engineHost: z
			.string()
			.optional()
			.default(() => getRivetRunEngineHost() ?? ENGINE_HOST),
		/**
		 * @experimental
		 *
		 * Port to bind the spawned local engine process to.
		 */
		enginePort: z
			.number()
			.int()
			.min(1)
			.max(65_535)
			.optional()
			.default(() => getRivetRunEnginePort() ?? ENGINE_PORT),
		/** @experimental */
		engineVersion: z
			.string()
			.optional()
			.default(() => getRivetRunEngineVersion() ?? VERSION),
		/**
		 * Starts the first-party Services actor host when RivetKit manages
		 * a local engine. Enabled by default for a managed local Engine. Set
		 * RIVET_RUN_SERVICES=0 or startServices: false to disable it.
		 */
		startServices: z.boolean().optional(),
		/**
		 * @experimental
		 *
		 * Automatically configure serverless nodes in the engine.
		 */
		configurePool: ConfigurePoolSchema.optional(),

		// MARK: Runtime-specific
		serverless: ServerlessConfigSchema.optional().default(() =>
			ServerlessConfigSchema.parse({}),
		),
		node: EnvoyConfigSchema.optional().default(() =>
			EnvoyConfigSchema.parse({}),
		),

		// MARK: Shutdown
		/**
		 * Graceful shutdown configuration for SIGINT/SIGTERM.
		 *
		 * When a persistent node is running (Mode A, started via `registry.start()`),
		 * rivetkit installs Node SIGINT/SIGTERM handlers that call into core's
		 * `shutdown()` and wait up to `gracePeriodMs` for the node to drain
		 * before re-raising the signal to let Node exit via its default path.
		 *
		 * Handlers are NOT installed when `handler(request)` is used alone
		 * (Mode B / serverless): platform runtimes (Cloudflare Workers, Vercel,
		 * Deno Deploy) own their own signal policy there, and `process.on` may
		 * not exist.
		 */
		shutdown: z
			.object({
				/**
				 * Wait this many milliseconds for the serve promise to resolve
				 * after calling `CoreRegistry::shutdown()`. Defaults to the
				 * engine's shutdown budget once the node connects: the pool's
				 * eviction delay and period, over which it stops the node's actors,
				 * plus the time each actor is given to stop. A
				 * signal-driven shutdown of a managed local development engine waits
				 * four seconds by default so actors can acknowledge stopping before
				 * a file watcher restarts the process.
				 *
				 * Set a longer period when a complete graceful node drain is required.
				 */
				gracePeriodMs: z.number().int().min(1_000).optional(),
				/**
				 * If true, rivetkit will not install SIGINT/SIGTERM handlers.
				 * Use when the host application owns signal policy and will
				 * call `nativeRegistry.shutdown()` itself.
				 */
				disableSignalHandlers: z.boolean().optional().default(false),
			})
			.optional()
			.default(() => ({
				disableSignalHandlers: false,
			})),
	})
	.transform((config, ctx) => {
		const isDevEnv = isDev();
		const sqliteBackend =
			config.sqlite?.backend ?? config.test?.sqliteBackend;

		if (config.runtime === "wasm" && sqliteBackend === "local") {
			ctx.addIssue({
				code: "custom",
				message:
					"WebAssembly runtime cannot use local SQLite. Use remote SQLite instead.",
				path:
					config.sqlite?.backend === "local"
						? ["sqlite"]
						: ["test", "sqliteBackend"],
			});
		}

		const sqlite =
			config.runtime === "wasm" && config.sqlite === undefined
				? { backend: "remote" as const }
				: config.sqlite;

		// Parse endpoint string (env var fallback is applied via transform above)
		const parsedEndpoint = config.endpoint
			? tryParseEndpoint(ctx, {
					endpoint: config.endpoint,
					path: ["endpoint"],
					namespace: config.namespace,
					token: config.token,
				})
			: undefined;

		// RIVET_ENDPOINT configures what RivetKit connects to. Use
		// engineHost/enginePort (or RIVET_RUN_ENGINE_HOST/PORT) to control the
		// spawned local engine bind address.
		if (config.startEngine && parsedEndpoint) {
			ctx.addIssue({
				code: "custom",
				message: "cannot specify both startEngine and endpoint",
			});
		}

		// Serverless pool configuration is disabled for v3.
		if (config.configurePool) {
			ctx.addIssue({
				code: "custom",
				message: "serverless is disabled in this version",
				path: ["configurePool"],
			});
		}

		// Flatten the endpoint and apply defaults for namespace/token.
		const localEngineEndpoint = buildEngineEndpoint(
			config.engineHost,
			config.enginePort,
		);
		const endpoint = config.startEngine
			? localEngineEndpoint
			: (parsedEndpoint?.endpoint ??
				(isDevEnv ? localEngineEndpoint : undefined));
		const engineSpawn = !parsedEndpoint && Boolean(endpoint);
		const startServices =
			config.startServices ?? getRivetRunServices() ?? engineSpawn;
		const validateServerlessEndpoint = Boolean(
			config.startEngine || parsedEndpoint,
		);
		// Namespace priority: parsed from endpoint URL > config value (includes env var) > "default"
		const namespace =
			parsedEndpoint?.namespace ?? config.namespace ?? "default";
		// Token priority: parsed from endpoint URL > config value (includes env var)
		const token =
			parsedEndpoint?.token ??
			config.token ??
			(endpoint && isLocalEngineEndpoint(endpoint)
				? "default"
				: undefined);

		// Parse publicEndpoint string (env var fallback is applied via transform in serverless schema)
		const parsedPublicEndpoint = config.serverless.publicEndpoint
			? tryParseEndpoint(ctx, {
					endpoint: config.serverless.publicEndpoint,
					path: ["serverless", "publicEndpoint"],
				})
			: undefined;

		// A failed endpoint parse leaves a fallback namespace that cannot be compared.
		if (
			(!config.endpoint || parsedEndpoint) &&
			parsedPublicEndpoint?.namespace &&
			parsedPublicEndpoint.namespace !== namespace
		) {
			ctx.addIssue({
				code: "custom",
				message: `publicEndpoint namespace "${parsedPublicEndpoint.namespace}" must match backend namespace "${namespace}"`,
				path: ["serverless", "publicEndpoint"],
			});
		}

		// In dev mode, clients connect directly to the local Rivet Engine.
		const publicEndpoint =
			parsedPublicEndpoint?.endpoint ??
			(isDevEnv && !parsedEndpoint ? endpoint : undefined);
		// We extract publicNamespace to validate that it matches the backend
		// namespace (see validation above), not for functional use.
		const publicNamespace = parsedPublicEndpoint?.namespace;
		const publicToken =
			parsedPublicEndpoint?.token ?? config.serverless.publicToken;

		// If endpoint is set or starting the engine, we'll use the engine driver.
		return {
			...config,
			sqlite,
			endpoint,
			engineSpawn,
			startServices,
			namespace,
			token,
			publicEndpoint,
			publicNamespace,
			publicToken,
			validateServerlessEndpoint,
			serverless: {
				...config.serverless,
				publicEndpoint,
			},
		};
	});

export type RegistryConfig = z.infer<typeof RegistryConfigSchema>;
export type RegistryConfigInput<A extends RegistryActors> = Omit<
	z.input<typeof RegistryConfigSchema>,
	"use"
> & { use: A };

export function buildActorNames(
	config: RegistryConfig,
): Record<string, { metadata: Record<string, unknown> }> {
	return Object.fromEntries(
		Object.keys(config.use).map((actorName) => {
			const definition = config.use[actorName];
			const options = definition.config.options ?? {};
			const runMeta = getRunMetadata(definition.config.run);
			const metadata: Record<string, unknown> = {};
			// Actor options take precedence over run metadata
			metadata.icon = options.icon ?? runMeta.icon;
			metadata.name = options.name ?? runMeta.name;
			// Remove undefined values
			if (!metadata.icon) delete metadata.icon;
			if (!metadata.name) delete metadata.name;
			return [actorName, { metadata }];
		}),
	);
}

// MARK: Documentation Schemas
// These schemas are JSON-serializable versions used for documentation generation.
// They exclude runtime-only fields (transforms, custom types, Logger instances).

export const DocConfigurePoolSchema = z
	.object({
		name: z.string().optional().describe("Name of the node pool."),
		url: z
			.string()
			.describe("URL of the serverless platform to configure nodes."),
		headers: z
			.record(z.string(), z.string())
			.optional()
			.describe(
				"Headers to include in requests to the serverless platform.",
			),
		requestLifespan: z
			.number()
			.optional()
			.describe("Maximum lifespan of a request in seconds."),
		drainGracePeriod: z
			.number()
			.optional()
			.describe(
				"Grace period before the serverless request is forcibly closed, in seconds.",
			),
		metadata: z
			.record(z.string(), z.unknown())
			.optional()
			.describe(
				"Additional metadata to pass to the serverless platform.",
			),
		metadataPollInterval: z
			.number()
			.optional()
			.describe(
				"Interval in milliseconds between metadata polls from the engine. Defaults to 10000 milliseconds (10 seconds).",
			),
		drainOnVersionUpgrade: z
			.boolean()
			.optional()
			.describe(
				"Drain nodes when a new version is deployed. Defaults to true.",
			),
	})
	.optional();

export const DocServerlessConfigSchema = z
	.object({
		basePath: z
			.string()
			.optional()
			.describe(
				"Base path for serverless API routes. Default: '/api/rivet'",
			),
		maxStartPayloadBytes: z
			.number()
			.optional()
			.describe(
				`Maximum POST /start body size in bytes. Default: ${DEFAULT_SERVERLESS_MAX_START_PAYLOAD_BYTES}`,
			),
		publicEndpoint: z
			.string()
			.optional()
			.describe(
				"The endpoint that clients should connect to. Supports URL auth syntax: https://namespace:token@api.rivet.dev",
			),
		publicToken: z
			.string()
			.optional()
			.describe(
				"Token that clients should use when connecting via the public endpoint.",
			),
	})
	.describe("Configuration for serverless deployment mode.");

export const DocEnvoyConfigSchema = z
	.object({
		totalSlots: z
			.number()
			.optional()
			.describe("Total number of actor slots available. Default: 100000"),
		poolName: z
			.string()
			.optional()
			.describe("Name of this node pool. Default: 'default'"),
		nodeKey: z
			.string()
			.optional()
			.describe("Deprecated. Authentication key for the node."),
		version: z
			.number()
			.optional()
			.describe("Version number of this node. Default: 1"),
	})
	.describe("Configuration for node mode.");

export const DocSqliteConfigSchema = z
	.object({
		backend: SqliteBackendSchema.optional().describe(
			"SQLite backend to use. Native defaults to local. Wasm defaults to remote and cannot use local.",
		),
	})
	.optional()
	.describe("SQLite runtime configuration.");

export const DocRegistryConfigSchema = z
	.object({
		workerThreads: z
			.object({
				entrypoint: z
					.string()
					.optional()
					.describe(
						"Module every worker thread imports, as a file URL or absolute path. Importing it must call setup(). Default: the file that calls setup()",
					),
				maxActorsPerThread: z
					.number()
					.int()
					.positive()
					.describe(
						"Most actors on one worker thread, counting actors that are starting or stopping. An actor that blocks its thread delays at most maxActorsPerThread - 1 others, at any load. 1 gives every actor its own thread; larger values use less memory per actor. Required",
					),
				maxThreads: z
					.number()
					.int()
					.positive()
					.optional()
					.describe(
						"Most worker threads of this registry. It holds at most maxThreads * maxActorsPerThread awake actors; a start beyond that is refused and logged as actor.worker_threads_full. Default: half the process memory limit divided by 64 MiB, rounded down to a minimum of one",
					),
			})
			.optional()
			.describe(
				"Experimental. Runs actor JavaScript on worker threads, at most maxActorsPerThread actors per thread. Leave it out to run every actor on the main thread. Requires the native runtime on Node.js or Bun.",
			),
		use: z
			.record(z.string(), z.unknown())
			.describe(
				"Actor definitions. Keys are actor names, values are actor definitions.",
			),
		maxIncomingMessageSize: z
			.number()
			.optional()
			.describe(
				"Maximum size of incoming WebSocket messages in bytes. Default: 65536",
			),
		maxOutgoingMessageSize: z
			.number()
			.optional()
			.describe(
				"Maximum size of outgoing WebSocket messages in bytes. Default: 1048576",
			),
		noWelcome: z
			.boolean()
			.optional()
			.describe("Disable the welcome message on startup. Default: false"),
		sqlite: DocSqliteConfigSchema,
		logging: z
			.object({
				level: LogLevelSchema.optional().describe(
					"Log level for RivetKit. Default: 'warn'",
				),
			})
			.optional()
			.describe("Logging configuration."),
		endpoint: z
			.string()
			.optional()
			.describe(
				"Endpoint URL to connect to Rivet Engine. Supports URL auth syntax: https://namespace:token@api.rivet.dev. Can also be set via RIVET_ENDPOINT environment variable.",
			),
		token: z
			.string()
			.optional()
			.describe(
				"Authentication token for Rivet Engine. Can also be set via RIVET_TOKEN environment variable.",
			),
		namespace: z
			.string()
			.optional()
			.describe(
				"Namespace to use. Default: 'default'. Can also be set via RIVET_NAMESPACE environment variable.",
			),
		headers: z
			.record(z.string(), z.string())
			.optional()
			.describe(
				"Additional headers to include in requests to Rivet Engine.",
			),
		staticDir: z
			.string()
			.optional()
			.describe(
				"Directory to serve static files from. When set, registry.start() serves static files alongside the actor API.",
			),
		httpBasePath: z
			.string()
			.optional()
			.describe("Base path for the local RivetKit API. Default: '/'"),
		httpPort: z
			.number()
			.optional()
			.describe("Port to run the local HTTP server on. Default: 6421"),
		httpHost: z
			.string()
			.optional()
			.describe("Host to bind the local HTTP server to."),
		startEngine: z
			.boolean()
			.optional()
			.describe(
				"Starts the full Rust engine process locally. Default: false",
			),
		engineVersion: z
			.string()
			.optional()
			.describe(
				"Version of the local engine package to use. Defaults to the current RivetKit version.",
			),
		startServices: z
			.boolean()
			.optional()
			.describe(
				"Starts Services when RivetKit manages a local Engine. Enabled by default for a managed local Engine. Set RIVET_RUN_SERVICES=0 or startServices: false to disable.",
			),
		configurePool: DocConfigurePoolSchema.describe(
			"Automatically configure serverless nodes in the engine.",
		),
		serverless: DocServerlessConfigSchema.optional(),
		node: DocEnvoyConfigSchema.optional(),
	})
	.describe("RivetKit registry configuration.");
