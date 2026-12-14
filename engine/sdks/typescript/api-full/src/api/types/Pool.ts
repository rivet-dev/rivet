import * as Rivet from "../index";

export interface Pool {
    /** Name of the node pool. */
    name: string;
    /** Drain nodes running an older version when a newer version connects. */
    drainOnVersionUpgrade: boolean;
    /** Seconds to wait before evicting actors from a draining node. */
    actorEvictionDelay: number;
    /** Seconds over which actors are evicted from a draining node. */
    actorEvictionPeriod: number;
    /** Rate at which actors are evicted from a draining node. Must be finite and greater than 0. */
    actorEvictionRate: number;
    /** Opaque JSON stored with the pool, or `null` when unset. */
    metadata: unknown;
    /** Experimental, and may change in any release. How the pool's nodes scale up: the endpoint the engine asks for a node when an actor of the pool finds none, or `null` when the pool has none. The engine POSTs the actor's `namespace`, `pool`, `actor_name` and `actor_id` as JSON, waits for any answer or `timeout_ms`, then looks for a node again. An actor that still finds none answers its waiting requests with `actor.no_nodes`. */
    scaleUpExperimental: Rivet.PoolScaleUp | null;
}
