import * as Rivet from "../../../../index";

export interface PoolsUpsertRequest {
    namespace?: string;
    drainOnVersionUpgrade?: boolean;
    actorEvictionDelay?: number;
    actorEvictionPeriod?: number;
    actorEvictionRate?: number;
    metadata?: unknown;
    /** Experimental, and may change in any release. How the pool's nodes scale up: the endpoint the engine asks for a node when an actor of the pool finds none, or `null` when the pool has none. The engine POSTs the actor's `namespace`, `pool`, `actor_name` and `actor_id` as JSON, waits for any answer or `timeout_ms`, then looks for a node again. An actor that still finds none answers its waiting requests with `actor.no_nodes`. */
    scaleUpExperimental?: Rivet.PoolScaleUp | null;
}
