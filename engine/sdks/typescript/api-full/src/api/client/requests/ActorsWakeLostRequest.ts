import * as Rivet from "../../index";

/**
 * One page of the lost actor index to wake, selected by `limit` and `cursor`. An empty body wakes the first page with the default limit.
 *
 * @example
 *     {
 *         namespace: "namespace",
 *         limit: 100
 *     }
 */
export interface ActorsWakeLostRequest {
    namespace?: string;
    /** Maximum number of lost actors to wake from the page, from 1 to 100. Defaults to 100. */
    limit?: number;
    /** Opaque cursor from a previous list or wake response's `pagination.cursor`, to continue from that page. */
    cursor?: string;
}
