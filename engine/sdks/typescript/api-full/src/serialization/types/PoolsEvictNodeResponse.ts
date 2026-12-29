import * as serializers from "../index";
import * as Rivet from "../../api/index";
import * as core from "../../core";

export const PoolsEvictNodeResponse: core.serialization.Schema<serializers.PoolsEvictNodeResponse.Raw, Rivet.PoolsEvictNodeResponse> = core.serialization.object({});

export declare namespace PoolsEvictNodeResponse {
    export type Raw = Record<string, never>;
}
