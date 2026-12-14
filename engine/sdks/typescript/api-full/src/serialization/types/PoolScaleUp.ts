import * as serializers from "../index";
import * as Rivet from "../../api/index";
import * as core from "../../core";

export const PoolScaleUp: core.serialization.ObjectSchema<serializers.PoolScaleUp.Raw, Rivet.PoolScaleUp> = core.serialization.object({
    url: core.serialization.string(),
    timeoutMs: core.serialization.property("timeout_ms", core.serialization.number().optional()),
});

export declare namespace PoolScaleUp {
    export interface Raw {
        url: string;
        timeout_ms?: number | null;
    }
}
