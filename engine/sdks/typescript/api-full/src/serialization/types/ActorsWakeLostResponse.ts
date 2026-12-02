import * as serializers from "../index";
import * as Rivet from "../../api/index";
import * as core from "../../core";
import { RivetId } from "./RivetId";
import { Pagination } from "./Pagination";

export const ActorsWakeLostResponse: core.serialization.ObjectSchema<serializers.ActorsWakeLostResponse.Raw, Rivet.ActorsWakeLostResponse> = core.serialization.object({
    woken: core.serialization.list(RivetId),
    skipped: core.serialization.list(RivetId),
    pagination: Pagination,
});

export declare namespace ActorsWakeLostResponse {
    export interface Raw {
        woken: (RivetId.Raw)[];
        skipped: (RivetId.Raw)[];
        pagination: Pagination.Raw;
    }
}
