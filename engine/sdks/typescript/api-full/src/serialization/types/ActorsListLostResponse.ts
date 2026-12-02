import * as serializers from "../index";
import * as Rivet from "../../api/index";
import * as core from "../../core";
import { Actor } from "./Actor";
import { Pagination } from "./Pagination";

export const ActorsListLostResponse: core.serialization.ObjectSchema<serializers.ActorsListLostResponse.Raw, Rivet.ActorsListLostResponse> = core.serialization.object({
    actors: core.serialization.list(Actor),
    pagination: Pagination,
});

export declare namespace ActorsListLostResponse {
    export interface Raw {
        actors: Actor.Raw[];
        pagination: Pagination.Raw;
    }
}
