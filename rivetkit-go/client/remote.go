package client

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"net/url"
	"strings"
	"sync"

	"github.com/coder/websocket"
)

const (
	userAgent = "ActorClient-Go/0.1"

	headerEncoding   = "x-rivet-encoding"
	headerConnParams = "x-rivet-conn-params"
	headerTarget     = "x-rivet-target"
	headerActor      = "x-rivet-actor"
	headerToken      = "x-rivet-token"
	headerNamespace  = "x-rivet-namespace"

	pathConnect         = "/connect"
	pathWebSocketPrefix = "/websocket/"

	wsProtocolStandard   = "rivet"
	wsProtocolTarget     = "rivet_target."
	wsProtocolActor      = "rivet_actor."
	wsProtocolEncoding   = "rivet_encoding."
	wsProtocolConnParams = "rivet_conn_params."
	wsProtocolConnID     = "rivet_conn."
	wsProtocolConnToken  = "rivet_conn_token."
	wsProtocolToken      = "rivet_token."

	defaultMaxInputSize = 4 * 1024
)

// queryKind is how an actor is addressed.
type queryKind int

const (
	queryGetForID queryKind = iota
	queryGetForKey
	queryGetOrCreate
	queryCreate
)

// actorQuery names an actor the way the Rust client's ActorQuery does.
type actorQuery struct {
	kind    queryKind
	name    string
	key     []string
	actorID string
	// input is the create input, nil for none.
	input  any
	region string
	pool   string
}

// gatewayTarget is how a data-plane request addresses its actor at the
// gateway: directly by id, or by a query the gateway resolves itself.
type gatewayTarget struct {
	direct  bool
	actorID string
	query   actorQuery
}

// resolvedConfig is the connection after the engine's metadata lookup, which
// may redirect clients to another endpoint, namespace or token.
type resolvedConfig struct {
	endpoint  string
	token     string
	namespace string
}

// remoteManager talks to the engine's REST API and gateway. It is the Go form
// of the Rust client's RemoteManager.
type remoteManager struct {
	conn            resolvedConnection
	headers         map[string]string
	maxInputSize    int
	disableMetadata bool
	http            *http.Client

	mu       sync.Mutex
	resolved *resolvedConfig
}

func newRemoteManager(conn resolvedConnection, cfg *config) *remoteManager {
	rm := &remoteManager{
		conn:            conn,
		headers:         cfg.headers,
		maxInputSize:    cfg.maxInputSize,
		disableMetadata: cfg.disableMetadataLookup,
		http:            cfg.httpClient,
	}
	if rm.maxInputSize <= 0 {
		rm.maxInputSize = defaultMaxInputSize
	}
	if rm.http == nil {
		rm.http = &http.Client{}
	}
	return rm
}

func (rm *remoteManager) baseConfig() resolvedConfig {
	return resolvedConfig{endpoint: rm.conn.endpoint, token: rm.conn.token, namespace: rm.conn.namespace}
}

// resolvedConfig returns the connection after the one-time metadata lookup;
// a failed lookup is retried on the next call.
func (rm *remoteManager) resolvedConfig(ctx context.Context) (resolvedConfig, error) {
	if rm.disableMetadata {
		return rm.baseConfig(), nil
	}
	rm.mu.Lock()
	defer rm.mu.Unlock()
	if rm.resolved != nil {
		return *rm.resolved, nil
	}
	resolved, err := rm.lookupMetadata(ctx)
	if err != nil {
		return resolvedConfig{}, err
	}
	rm.resolved = &resolved
	return resolved, nil
}

func (rm *remoteManager) lookupMetadata(ctx context.Context) (resolvedConfig, error) {
	base := rm.baseConfig()
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, combineURLPath(base.endpoint, "/metadata"), nil)
	if err != nil {
		return resolvedConfig{}, err
	}
	rm.applyCommonHeaders(req.Header, base)
	resp, err := rm.http.Do(req)
	if err != nil {
		return resolvedConfig{}, fmt.Errorf("client: fetch metadata: %w", err)
	}
	defer resp.Body.Close()
	if resp.StatusCode/100 != 2 {
		return resolvedConfig{}, fmt.Errorf("client: failed to fetch metadata: %s", resp.Status)
	}
	var metadata struct {
		ClientEndpoint  *string `json:"clientEndpoint"`
		ClientNamespace *string `json:"clientNamespace"`
		ClientToken     *string `json:"clientToken"`
	}
	if err := json.NewDecoder(resp.Body).Decode(&metadata); err != nil {
		return resolvedConfig{}, fmt.Errorf("client: decode metadata: %w", err)
	}
	resolved := base
	if metadata.ClientEndpoint != nil {
		resolved.endpoint = *metadata.ClientEndpoint
	}
	if metadata.ClientNamespace != nil {
		resolved.namespace = *metadata.ClientNamespace
	}
	if metadata.ClientToken != nil {
		resolved.token = *metadata.ClientToken
	}
	return resolved, nil
}

// applyCommonHeaders adds what every engine request carries: the user agent,
// the configured headers, the token and the namespace. A configured
// traceparent or tracestate is never sent, since it would pin every call to
// one span.
func (rm *remoteManager) applyCommonHeaders(h http.Header, cfg resolvedConfig) {
	h.Set("User-Agent", userAgent)
	for name, value := range rm.headers {
		if isTraceContextHeader(name) {
			continue
		}
		h.Set(name, value)
	}
	if cfg.token != "" {
		h.Set(headerToken, cfg.token)
	}
	if cfg.namespace != "" {
		h.Set(headerNamespace, cfg.namespace)
	}
}

func isTraceContextHeader(name string) bool {
	return strings.EqualFold(name, "traceparent") || strings.EqualFold(name, "tracestate")
}

// REST actor API.

type actorRecord struct {
	ActorID string `json:"actor_id"`
	Name    string `json:"name"`
	Key     string `json:"key"`
}

type actorsListResponse struct {
	Actors []actorRecord `json:"actors"`
}

type actorsCreateRequest struct {
	Name string `json:"name"`
	Key  string `json:"key"`
	// Input is base64 CBOR, as the other clients send it.
	Input       *string `json:"input,omitempty"`
	Pool        string  `json:"pool"`
	CrashPolicy string  `json:"crash_policy"`
}

type actorsCreateResponse struct {
	Actor actorRecord `json:"actor"`
}

func (rm *remoteManager) restRequest(ctx context.Context, cfg resolvedConfig, method, path string, body any) (*http.Response, error) {
	var reader io.Reader
	if body != nil {
		encoded, err := json.Marshal(body)
		if err != nil {
			return nil, err
		}
		reader = bytes.NewReader(encoded)
	}
	req, err := http.NewRequestWithContext(ctx, method, combineURLPath(cfg.endpoint, path), reader)
	if err != nil {
		return nil, err
	}
	if body != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	rm.applyCommonHeaders(req.Header, cfg)
	return rm.http.Do(req)
}

func (rm *remoteManager) getForID(ctx context.Context, name, actorID string) (string, bool, error) {
	cfg, err := rm.resolvedConfig(ctx)
	if err != nil {
		return "", false, err
	}
	path := fmt.Sprintf("/actors?namespace=%s&name=%s&actor_ids=%s", url.QueryEscape(cfg.namespace), url.QueryEscape(name), url.QueryEscape(actorID))
	resp, err := rm.restRequest(ctx, cfg, http.MethodGet, path, nil)
	if err != nil {
		return "", false, err
	}
	defer resp.Body.Close()
	if resp.StatusCode/100 != 2 {
		return "", false, fmt.Errorf("client: failed to get actor: %s", resp.Status)
	}
	var data actorsListResponse
	if err := json.NewDecoder(resp.Body).Decode(&data); err != nil {
		return "", false, err
	}
	if len(data.Actors) == 0 || data.Actors[0].Name != name {
		return "", false, nil
	}
	return data.Actors[0].ActorID, true, nil
}

func (rm *remoteManager) getWithKey(ctx context.Context, name string, key []string) (string, bool, error) {
	cfg, err := rm.resolvedConfig(ctx)
	if err != nil {
		return "", false, err
	}
	path := fmt.Sprintf("/actors?namespace=%s&name=%s&key=%s", url.QueryEscape(cfg.namespace), url.QueryEscape(name), url.QueryEscape(slashKey(key)))
	resp, err := rm.restRequest(ctx, cfg, http.MethodGet, path, nil)
	if err != nil {
		return "", false, err
	}
	defer resp.Body.Close()
	if resp.StatusCode == http.StatusNotFound {
		return "", false, nil
	}
	if resp.StatusCode/100 != 2 {
		return "", false, fmt.Errorf("client: failed to get actor by key: %s", resp.Status)
	}
	var data actorsListResponse
	if err := json.NewDecoder(resp.Body).Decode(&data); err != nil {
		return "", false, err
	}
	if len(data.Actors) == 0 {
		return "", false, nil
	}
	return data.Actors[0].ActorID, true, nil
}

func encodeInput(input any) (*string, error) {
	if input == nil {
		return nil, nil
	}
	encoded, err := cborEnc.Marshal(input)
	if err != nil {
		return nil, fmt.Errorf("client: encode actor input: %w", err)
	}
	text := base64.StdEncoding.EncodeToString(encoded)
	return &text, nil
}

func (rm *remoteManager) createRequest(name string, key []string, input any, pool string) (actorsCreateRequest, error) {
	encoded, err := encodeInput(input)
	if err != nil {
		return actorsCreateRequest{}, err
	}
	if pool == "" {
		pool = rm.conn.pool
	}
	return actorsCreateRequest{Name: name, Key: slashKey(key), Input: encoded, Pool: pool, CrashPolicy: "destroy"}, nil
}

func (rm *remoteManager) getOrCreateWithKey(ctx context.Context, name string, key []string, input any, pool string) (string, error) {
	cfg, err := rm.resolvedConfig(ctx)
	if err != nil {
		return "", err
	}
	body, err := rm.createRequest(name, key, input, pool)
	if err != nil {
		return "", err
	}
	resp, err := rm.restRequest(ctx, cfg, http.MethodPut, "/actors?namespace="+url.QueryEscape(cfg.namespace), body)
	if err != nil {
		return "", err
	}
	defer resp.Body.Close()
	if resp.StatusCode/100 != 2 {
		text, _ := io.ReadAll(resp.Body)
		// The key is reserved in another datacenter: read it back instead,
		// which heals the race the way the other clients do.
		if isKeyReservedElsewhere(text) {
			slog.Warn("client: actor key reserved in different datacenter, falling back to get by key", "name", name)
			actorID, found, err := rm.getWithKey(ctx, name, key)
			if err != nil {
				return "", err
			}
			if !found {
				return "", errors.New("client: actor key reserved in different datacenter but get by key found no actor")
			}
			return actorID, nil
		}
		return "", fmt.Errorf("client: failed to get or create actor (%s): %s", resp.Status, strings.TrimSpace(string(text)))
	}
	var data actorsCreateResponse
	if err := json.NewDecoder(resp.Body).Decode(&data); err != nil {
		return "", err
	}
	return data.Actor.ActorID, nil
}

func isKeyReservedElsewhere(body []byte) bool {
	var e struct {
		Group string `json:"group"`
		Code  string `json:"code"`
	}
	return json.Unmarshal(body, &e) == nil && e.Group == "actor" && e.Code == "key_reserved_in_different_datacenter"
}

func (rm *remoteManager) createActor(ctx context.Context, name string, key []string, input any, pool string) (string, error) {
	cfg, err := rm.resolvedConfig(ctx)
	if err != nil {
		return "", err
	}
	body, err := rm.createRequest(name, key, input, pool)
	if err != nil {
		return "", err
	}
	resp, err := rm.restRequest(ctx, cfg, http.MethodPost, "/actors?namespace="+url.QueryEscape(cfg.namespace), body)
	if err != nil {
		return "", err
	}
	defer resp.Body.Close()
	if resp.StatusCode/100 != 2 {
		text, _ := io.ReadAll(resp.Body)
		return "", fmt.Errorf("client: failed to create actor (%s): %s", resp.Status, strings.TrimSpace(string(text)))
	}
	var data actorsCreateResponse
	if err := json.NewDecoder(resp.Body).Decode(&data); err != nil {
		return "", err
	}
	return data.Actor.ActorID, nil
}

var errActorNotFound = &Error{Group: "actor", Code: "not_found", Message: "actor not found"}

func (rm *remoteManager) resolveActorID(ctx context.Context, q actorQuery) (string, error) {
	switch q.kind {
	case queryGetForID:
		id, found, err := rm.getForID(ctx, q.name, q.actorID)
		if err != nil {
			return "", err
		}
		if !found {
			return "", errActorNotFound
		}
		return id, nil
	case queryGetForKey:
		id, found, err := rm.getWithKey(ctx, q.name, q.key)
		if err != nil {
			return "", err
		}
		if !found {
			return "", errActorNotFound
		}
		return id, nil
	case queryGetOrCreate:
		return rm.getOrCreateWithKey(ctx, q.name, q.key, q.input, q.pool)
	default:
		return rm.createActor(ctx, q.name, q.key, q.input, q.pool)
	}
}

// gatewayTarget resolves a query for a data-plane request. Key queries are
// resolved by the gateway from the URL; getForId and create address the
// actor directly.
func (rm *remoteManager) gatewayTarget(ctx context.Context, q actorQuery) (gatewayTarget, error) {
	switch q.kind {
	case queryGetForID:
		return gatewayTarget{direct: true, actorID: q.actorID}, nil
	case queryCreate:
		actorID, err := rm.createActor(ctx, q.name, q.key, q.input, q.pool)
		if err != nil {
			return gatewayTarget{}, err
		}
		return gatewayTarget{direct: true, actorID: actorID}, nil
	default:
		return gatewayTarget{query: q}, nil
	}
}

// sendRequest sends a data-plane request through the gateway.
func (rm *remoteManager) sendRequest(ctx context.Context, target gatewayTarget, path, method string, headers http.Header, body io.Reader) (*http.Response, error) {
	cfg, err := rm.resolvedConfig(ctx)
	if err != nil {
		return nil, err
	}
	targetURL, err := rm.buildGatewayURL(cfg, target, path)
	if err != nil {
		return nil, err
	}
	req, err := http.NewRequestWithContext(ctx, method, targetURL, body)
	if err != nil {
		return nil, err
	}
	for name, values := range headers {
		req.Header[http.CanonicalHeaderKey(name)] = append([]string(nil), values...)
	}
	if target.direct {
		req.Header.Set(headerTarget, "actor")
		req.Header.Set(headerActor, target.actorID)
	}
	rm.applyCommonHeaders(req.Header, cfg)
	return rm.http.Do(req)
}

// Gateway URLs.

func (rm *remoteManager) gatewayURLWithPath(q actorQuery, path string) (string, error) {
	cfg := rm.baseConfig()
	switch q.kind {
	case queryGetForID:
		return rm.buildActorGatewayURL(cfg, q.actorID, path), nil
	case queryGetForKey, queryGetOrCreate:
		return rm.buildQueryGatewayURL(cfg, q, path)
	default:
		return "", errors.New("client: gateway URL does not support create actor queries")
	}
}

func (rm *remoteManager) websocketGatewayURLWithPath(q actorQuery, path string) (string, error) {
	u, err := rm.gatewayURLWithPath(q, normalizeRawWebSocketPath(path))
	if err != nil {
		return "", err
	}
	return websocketURL(u)
}

func (rm *remoteManager) buildGatewayURL(cfg resolvedConfig, target gatewayTarget, path string) (string, error) {
	if target.direct {
		return rm.buildActorGatewayURL(cfg, target.actorID, path), nil
	}
	return rm.buildQueryGatewayURL(cfg, target.query, path)
}

func (rm *remoteManager) buildActorGatewayURL(cfg resolvedConfig, actorID, path string) string {
	segment := percentEncode(actorID)
	if cfg.token != "" {
		segment += "@" + percentEncode(cfg.token)
	}
	return combineURLPath(cfg.endpoint, "/gateway/"+segment+path)
}

// buildQueryGatewayURL carries the key and create options as `rvt-*`
// parameters, so the gateway resolves, and for getOrCreate creates, the actor
// itself.
func (rm *remoteManager) buildQueryGatewayURL(cfg resolvedConfig, q actorQuery, path string) (string, error) {
	if cfg.namespace == "" {
		return "", errors.New("client: actor query namespace must not be empty")
	}
	method := "get"
	if q.kind == queryGetOrCreate {
		method = "getOrCreate"
	} else if q.kind != queryGetForKey {
		return "", errors.New("client: query gateway URL only supports get and getOrCreate queries")
	}
	params := []string{param("rvt-namespace", cfg.namespace), param("rvt-method", method)}
	if key, ok := gatewayQueryKey(q.key); ok {
		params = append(params, param("rvt-key", key))
	}
	if q.input != nil {
		encoded, err := cborEnc.Marshal(q.input)
		if err != nil {
			return "", fmt.Errorf("client: encode actor input: %w", err)
		}
		if len(encoded) > rm.maxInputSize {
			return "", fmt.Errorf("client: actor query input exceeds the maximum input size (%d > %d bytes)", len(encoded), rm.maxInputSize)
		}
		params = append(params, param("rvt-input", base64.RawURLEncoding.EncodeToString(encoded)))
	}
	if method == "getOrCreate" {
		pool := q.pool
		if pool == "" {
			pool = rm.conn.pool
		}
		params = append(params, param("rvt-runner", pool), param("rvt-crash-policy", "sleep"))
	}
	if q.region != "" {
		params = append(params, param("rvt-region", q.region))
	}
	if cfg.token != "" {
		params = append(params, param("rvt-token", cfg.token))
	}
	query := strings.Join(params, "&")
	// Merge with the forwarded path's own query string instead of adding a
	// second `?`.
	separator := "?"
	switch {
	case strings.HasSuffix(path, "?") || strings.HasSuffix(path, "&"):
		separator = ""
	case strings.Contains(path, "?"):
		separator = "&"
	}
	return combineURLPath(cfg.endpoint, "/gateway/"+percentEncode(q.name)+path+separator+query), nil
}

func param(key, value string) string {
	return percentEncode(key) + "=" + percentEncode(value)
}

// WebSockets.

// openWebSocket opens the actor connection protocol socket at `/connect`.
func (rm *remoteManager) openWebSocket(ctx context.Context, target gatewayTarget, enc Encoding, params any, connID, connToken string) (*websocket.Conn, error) {
	cfg, err := rm.resolvedConfig(ctx)
	if err != nil {
		return nil, err
	}
	httpURL, err := rm.buildGatewayURL(cfg, target, pathConnect)
	if err != nil {
		return nil, err
	}
	wsURL, err := websocketURL(httpURL)
	if err != nil {
		return nil, err
	}
	protocols := []string{wsProtocolStandard}
	if target.direct {
		protocols = append(protocols, wsProtocolTarget+"actor", wsProtocolActor+target.actorID)
	}
	protocols = append(protocols, wsProtocolEncoding+enc.String())
	if cfg.token != "" {
		protocols = append(protocols, wsProtocolToken+cfg.token)
	}
	if params != nil {
		text, err := json.Marshal(params)
		if err != nil {
			return nil, fmt.Errorf("client: encode connection params: %w", err)
		}
		protocols = append(protocols, wsProtocolConnParams+percentEncode(string(text)))
	}
	if connID != "" {
		protocols = append(protocols, wsProtocolConnID+connID)
	}
	if connToken != "" {
		protocols = append(protocols, wsProtocolConnToken+connToken)
	}
	return rm.dial(ctx, wsURL, protocols)
}

// openRawWebSocket opens a socket to the actor's OnWebSocket hook at path.
func (rm *remoteManager) openRawWebSocket(ctx context.Context, target gatewayTarget, path string, params any, protocols []string) (*websocket.Conn, error) {
	cfg, err := rm.resolvedConfig(ctx)
	if err != nil {
		return nil, err
	}
	httpURL, err := rm.buildGatewayURL(cfg, target, normalizeRawWebSocketPath(path))
	if err != nil {
		return nil, err
	}
	wsURL, err := websocketURL(httpURL)
	if err != nil {
		return nil, err
	}
	all := []string{wsProtocolStandard}
	if target.direct {
		all = append(all, wsProtocolTarget+"actor", wsProtocolActor+target.actorID)
	}
	if cfg.token != "" {
		all = append(all, wsProtocolToken+cfg.token)
	}
	if params != nil {
		text, err := json.Marshal(params)
		if err != nil {
			return nil, fmt.Errorf("client: encode connection params: %w", err)
		}
		all = append(all, wsProtocolConnParams+percentEncode(string(text)))
	}
	all = append(all, protocols...)
	return rm.dial(ctx, wsURL, all)
}

func (rm *remoteManager) dial(ctx context.Context, wsURL string, protocols []string) (*websocket.Conn, error) {
	headers := make(http.Header)
	for name, value := range rm.headers {
		if isTraceContextHeader(name) {
			continue
		}
		headers.Set(name, value)
	}
	conn, resp, err := websocket.Dial(ctx, wsURL, &websocket.DialOptions{
		HTTPClient:   rm.http,
		HTTPHeader:   headers,
		Subprotocols: protocols,
	})
	if err != nil {
		if resp != nil {
			return nil, fmt.Errorf("client: websocket handshake failed with status %d: %w", resp.StatusCode, err)
		}
		return nil, err
	}
	// The gateway hands actors frames of any size; the default 32 KiB read
	// limit would cut long events and action results off.
	conn.SetReadLimit(-1)
	return conn, nil
}

// Helpers.

// combineURLPath joins a request path onto the endpoint, whose normalized
// form may end in `/`.
func combineURLPath(endpoint, path string) string {
	return strings.TrimRight(endpoint, "/") + path
}

func websocketURL(httpURL string) (string, error) {
	switch {
	case strings.HasPrefix(httpURL, "https://"):
		return "wss://" + strings.TrimPrefix(httpURL, "https://"), nil
	case strings.HasPrefix(httpURL, "http://"):
		return "ws://" + strings.TrimPrefix(httpURL, "http://"), nil
	}
	return "", errors.New("client: invalid endpoint URL")
}

func normalizeFetchPath(path string) string {
	path = strings.TrimLeft(path, "/")
	if path == "" {
		return "/request"
	}
	return "/request/" + path
}

func normalizeRawWebSocketPath(path string) string {
	pathPart, query, _ := strings.Cut(path, "?")
	pathPart = strings.TrimLeft(pathPart, "/")
	if query == "" {
		return pathWebSocketPrefix + pathPart
	}
	return pathWebSocketPrefix + pathPart + "?" + query
}

// percentEncode escapes everything but unreserved characters, like the
// `urlencoding` crate the Rust client uses, so the gateway decodes the same
// bytes from every client.
func percentEncode(s string) string {
	const hex = "0123456789ABCDEF"
	var b strings.Builder
	for i := 0; i < len(s); i++ {
		c := s[i]
		if 'a' <= c && c <= 'z' || 'A' <= c && c <= 'Z' || '0' <= c && c <= '9' || c == '-' || c == '_' || c == '.' || c == '~' {
			b.WriteByte(c)
			continue
		}
		b.WriteByte('%')
		b.WriteByte(hex[c>>4])
		b.WriteByte(hex[c&15])
	}
	return b.String()
}
