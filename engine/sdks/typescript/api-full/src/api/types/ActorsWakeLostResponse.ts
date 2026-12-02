import * as Rivet from "../index";

export interface ActorsWakeLostResponse {
    /** Actors the namespace holds that were sent a start attempt, whether or not they were listed as lost. */
    woken: (Rivet.RivetId)[];
    /** Actors the namespace does not hold, for example destroyed since they were listed, left untouched. */
    skipped: (Rivet.RivetId)[];
    /** The next page for a page wake; `cursor` is `null` for a wake by IDs. */
    pagination: Rivet.Pagination;
}
