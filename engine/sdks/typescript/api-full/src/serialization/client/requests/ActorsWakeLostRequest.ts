import * as serializers from "../../index";
import * as Rivet from "../../../api/index";
import * as core from "../../../core";

export const ActorsWakeLostRequest: core.serialization.Schema<
    serializers.ActorsWakeLostRequest.Raw,
    Omit<Rivet.ActorsWakeLostRequest, "namespace">
> = core.serialization.object({
    limit: core.serialization.number().optional(),
    cursor: core.serialization.string().optional(),
});

export declare namespace ActorsWakeLostRequest {
    export interface Raw {
        limit?: number | null;
        cursor?: string | null;
    }
}
