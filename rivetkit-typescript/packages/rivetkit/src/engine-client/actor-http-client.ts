import type { ClientConfig } from "@/client/config";
import {
	HEADER_RIVET_ACTOR,
	HEADER_RIVET_NAMESPACE,
	HEADER_RIVET_RAY_ID,
	HEADER_RIVET_SKIP_READY_WAIT,
	HEADER_RIVET_TARGET,
	HEADER_RIVET_TOKEN,
	HEADER_TRACEPARENT,
	HEADER_TRACESTATE,
} from "@/common/actor-router-consts";
import { readRequestBody } from "@/common/fetch-like";
import {
	type GatewayRequest,
	type GatewayRequestOptions,
	shouldSkipReadyWait,
} from "./driver";

export interface HttpGatewayRequestOptions extends GatewayRequestOptions {
	directActorId?: string;
}

export async function sendHttpRequestToGateway(
	runConfig: ClientConfig,
	gatewayUrl: string,
	actorRequest: GatewayRequest,
	options: HttpGatewayRequestOptions = {},
): Promise<Response> {
	const fetchImpl = runConfig.fetch ?? fetch;
	if ("kind" in actorRequest) {
		// Already bytes: send them as they are. `credentials` matches the
		// `Request` the client used to build for these calls.
		return fetchImpl(gatewayUrl, {
			method: actorRequest.method,
			headers: buildGuardHeaders(
				runConfig,
				actorRequest.headers,
				options,
			),
			body: actorRequest.body,
			signal: actorRequest.signal,
			credentials: "include",
		});
	}

	let bodyToSend: ArrayBuffer | null = null;
	const guardHeaders = buildGuardHeaders(
		runConfig,
		actorRequest.headers,
		options,
	);

	if (actorRequest.method !== "GET" && actorRequest.method !== "HEAD") {
		if (actorRequest.bodyUsed) {
			throw new Error("Request body has already been consumed");
		}

		// Browsers reject ReadableStream request bodies, so send bytes.
		const bytes = await readRequestBody(actorRequest);
		if (bytes.byteLength > 0) {
			bodyToSend = bytes;
			guardHeaders.delete("transfer-encoding");
			guardHeaders.delete("content-length");
		}
	}

	return fetchImpl(gatewayUrl, {
		method: actorRequest.method,
		headers: guardHeaders,
		body: bodyToSend,
		signal: actorRequest.signal,
		mode: actorRequest.mode,
		credentials: actorRequest.credentials,
		redirect: actorRequest.redirect,
		referrer: actorRequest.referrer,
		referrerPolicy: actorRequest.referrerPolicy,
		integrity: actorRequest.integrity,
		keepalive: actorRequest.keepalive,
	});
}

function buildGuardHeaders(
	runConfig: ClientConfig,
	requestHeaders: Headers | Record<string, string>,
	options: HttpGatewayRequestOptions,
): Headers {
	// Copy all headers from the original request
	const headers = new Headers(requestHeaders);
	// The request's own trace context and ray ID win over configured headers.
	const traceparent = headers.get(HEADER_TRACEPARENT);
	const tracestate = headers.get(HEADER_TRACESTATE);
	const requestRayId = headers.get(HEADER_RIVET_RAY_ID);
	// Add extra headers from config
	for (const [key, value] of Object.entries(runConfig.headers)) {
		headers.set(key, value as string);
	}
	// Configured trace context is never sent: it would pin every call to one span.
	headers.delete(HEADER_TRACEPARENT);
	headers.delete(HEADER_TRACESTATE);
	if (traceparent !== null) headers.set(HEADER_TRACEPARENT, traceparent);
	if (tracestate !== null) headers.set(HEADER_TRACESTATE, tracestate);
	if (requestRayId !== null) {
		headers.set(HEADER_RIVET_RAY_ID, requestRayId);
	}
	// Add guard-specific headers
	if (runConfig.token) {
		headers.set(HEADER_RIVET_TOKEN, runConfig.token);
	}
	if (options.directActorId !== undefined) {
		headers.set(HEADER_RIVET_TARGET, "actor");
		headers.set(HEADER_RIVET_ACTOR, options.directActorId);
		// An actor ID resolves within its namespace. Without one the gateway falls back
		// to the token's namespace, or to `default` for the admin token.
		if (runConfig.namespace) {
			headers.set(HEADER_RIVET_NAMESPACE, runConfig.namespace);
		}
	}
	if (shouldSkipReadyWait(options)) {
		headers.set(HEADER_RIVET_SKIP_READY_WAIT, "1");
	}
	return headers;
}
