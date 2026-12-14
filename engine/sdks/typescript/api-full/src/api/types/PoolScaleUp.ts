export interface PoolScaleUp {
    /** Endpoint the control plane POSTs to. Put a credential in the path or query, like a webhook token: credentials in the URL's user info are refused with `pool.invalid`, and so are a fragment and any URL the control plane's outbound destination policy does not allow. The URL is stored and returned in normalized form, with an international host in punycode and other characters percent-encoded. */
    url: string;
    /** Milliseconds the engine waits for the endpoint's answer before it looks for a node again. Any answer counts, whatever its status. */
    timeoutMs?: number;
}
