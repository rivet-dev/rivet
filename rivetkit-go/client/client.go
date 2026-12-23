// Package client calls Rivet Actors from any Go program: resolve an actor by
// its definition and key, call its actions, open a connection and subscribe
// to its events. It is the Go form of the Rust `rivetkit::client`, speaks
// the same gateway protocol in CBOR or JSON, and has no cgo: a program that
// only calls actors stays pure Go.
//
// Calls are typed by the actor's own methods. A handle from GetOrCreate is an
// ActorHandle[A] for the actor type A, and Call takes the method expression
// the actor registered, so the argument and result types are checked by the
// compiler and the wire name is derived from the method:
//
//	counter, err := client.GetOrCreate(cli, helloworld.CounterDefinition, []string{"my-counter"})
//	count, err := client.Call(ctx, counter, (*helloworld.Counter).Increment, helloworld.IncrementArgs{Amount: 1})
//
// Actors written in another language are addressed by name through the
// methods on Client, and called with CallRaw and OnRaw.
package client

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"io"
	"net/http"
	"sync"
	"sync/atomic"

	"github.com/coder/websocket"

	"github.com/rivet-dev/rivetkit-go/v3/rivetkit"
)

// Error is the structured error returned by failed calls; it is the same type
// as rivetkit.Error.
type Error = rivetkit.Error

type config struct {
	endpoint              string
	token                 string
	tokenSet              bool
	namespace             string
	namespaceSet          bool
	pool                  string
	headers               map[string]string
	maxInputSize          int
	encoding              Encoding
	disableMetadataLookup bool
	httpClient            *http.Client
}

// Option configures a Client.
type Option func(*config)

// WithToken sets the engine token. It falls back to `RIVET_TOKEN`, then to
// `default` for an engine on this machine; a remote endpoint without a
// token connects unauthenticated.
func WithToken(token string) Option {
	return func(c *config) { c.token, c.tokenSet = token, true }
}

// WithNamespace sets the namespace. It falls back to `RIVET_NAMESPACE`,
// then `default`.
func WithNamespace(namespace string) Option {
	return func(c *config) { c.namespace, c.namespaceSet = namespace, true }
}

// WithPool sets the node pool new actors are created in. It falls back to
// `RIVET_POOL`, then `default`.
func WithPool(pool string) Option {
	return func(c *config) { c.pool = pool }
}

// WithHeader adds a header to every engine request.
func WithHeader(name, value string) Option {
	return func(c *config) {
		if c.headers == nil {
			c.headers = make(map[string]string)
		}
		c.headers[name] = value
	}
}

// WithMaxInputSize bounds the encoded create input a gateway URL may carry;
// the default is 4 KiB.
func WithMaxInputSize(bytes int) Option {
	return func(c *config) { c.maxInputSize = bytes }
}

// WithEncoding selects the wire encoding; the default is CBOR.
func WithEncoding(encoding Encoding) Option {
	return func(c *config) { c.encoding = encoding }
}

// WithoutMetadataLookup skips the engine metadata request that may redirect
// the client to another endpoint, namespace or token.
func WithoutMetadataLookup() Option {
	return func(c *config) { c.disableMetadataLookup = true }
}

// WithHTTPClient sets the HTTP client every request and websocket handshake
// uses. The default has no timeout so streaming responses can run
// indefinitely.
func WithHTTPClient(client *http.Client) Option {
	return func(c *config) { c.httpClient = client }
}

// Client talks to the engine. It is safe for concurrent use.
type Client struct {
	rm     *remoteManager
	codec  codec
	ctx    context.Context
	cancel context.CancelFunc
	closed atomic.Bool
}

// New creates a client for the engine at endpoint. The endpoint may carry
// the namespace and token as URL auth (`https://namespace:token@host`); a
// credential given both there and as an option is an error, and so is an
// endpoint that is not a URL.
func New(endpoint string, opts ...Option) (*Client, error) {
	cfg := config{endpoint: endpoint}
	for _, opt := range opts {
		opt(&cfg)
	}
	conn, err := resolveConnection(&cfg)
	if err != nil {
		return nil, fmt.Errorf("client: %w", err)
	}
	ctx, cancel := context.WithCancel(context.Background())
	return &Client{rm: newRemoteManager(conn, &cfg), codec: codecFor(cfg.encoding), ctx: ctx, cancel: cancel}, nil
}

// FromActor builds the client an actor uses to reach other actors in its
// own engine, the Rust `Ctx::client`.
func FromActor(ctx *rivetkit.Context) (*Client, error) {
	cfg, err := ctx.ClientConfig()
	if err != nil {
		return nil, err
	}
	opts := []Option{WithNamespace(cfg.Namespace), WithPool(cfg.Pool), WithoutMetadataLookup()}
	if cfg.Token != "" {
		opts = append(opts, WithToken(cfg.Token))
	}
	return New(cfg.Endpoint, opts...)
}

// Close stops every connection opened through the client from reconnecting
// and ends their calls. Handles stay usable for stateless calls.
func (c *Client) Close() error {
	if c.closed.CompareAndSwap(false, true) {
		c.cancel()
	}
	return nil
}

// ActorOption configures how an actor is resolved or created.
type ActorOption func(*actorOptions)

type actorOptions struct {
	params any
	input  any
	region string
	pool   string
}

// WithParams sets the connection parameters the actor sees in
// OnBeforeConnect and through Conn.Params. They are sent as JSON.
func WithParams(params any) ActorOption {
	return func(o *actorOptions) { o.params = params }
}

// WithInput sets the input a newly created actor receives.
func WithInput(input any) ActorOption {
	return func(o *actorOptions) { o.input = input }
}

// WithRegion picks the region a newly created actor runs in.
func WithRegion(region string) ActorOption {
	return func(o *actorOptions) { o.region = region }
}

// WithActorPool picks the node pool a newly created actor runs in,
// overriding the client's pool.
func WithActorPool(pool string) ActorOption {
	return func(o *actorOptions) { o.pool = pool }
}

func applyActorOptions(opts []ActorOption) actorOptions {
	var o actorOptions
	for _, opt := range opts {
		opt(&o)
	}
	return o
}

func (c *Client) newHandle(q actorQuery, params any) *Handle {
	return &Handle{rm: c.rm, codec: c.codec, params: params, query: q, clientCtx: c.ctx}
}

// Get returns a handle for an existing actor by name; it fails on use if the
// actor does not exist. The typed form for actors defined in Go is the
// package-level Get.
func (c *Client) Get(name string, key []string, opts ...ActorOption) (*Handle, error) {
	o := applyActorOptions(opts)
	return c.newHandle(actorQuery{kind: queryGetForKey, name: name, key: cloneKey(key)}, o.params), nil
}

// GetOrCreate returns a handle by name that creates the actor on first use.
func (c *Client) GetOrCreate(name string, key []string, opts ...ActorOption) (*Handle, error) {
	o := applyActorOptions(opts)
	return c.newHandle(actorQuery{kind: queryGetOrCreate, name: name, key: cloneKey(key), input: o.input, region: o.region, pool: o.pool}, o.params), nil
}

// GetForID returns a handle for the actor with the given id.
func (c *Client) GetForID(name, actorID string, opts ...ActorOption) (*Handle, error) {
	o := applyActorOptions(opts)
	return c.newHandle(actorQuery{kind: queryGetForID, name: name, actorID: actorID}, o.params), nil
}

// Create creates a new actor by name and returns its handle.
func (c *Client) Create(ctx context.Context, name string, key []string, opts ...ActorOption) (*Handle, error) {
	o := applyActorOptions(opts)
	actorID, err := c.rm.createActor(ctx, name, cloneKey(key), o.input, o.pool)
	if err != nil {
		return nil, err
	}
	return c.newHandle(actorQuery{kind: queryGetForID, name: name, actorID: actorID}, o.params), nil
}

func cloneKey(key []string) []string {
	if key == nil {
		return []string{}
	}
	return append([]string(nil), key...)
}

// Get is Client.Get for an actor defined in Go: the handle is typed by the
// definition's actor type.
func Get[A any](c *Client, def rivetkit.Def[A], key []string, opts ...ActorOption) (*ActorHandle[A], error) {
	h, err := c.Get(def.Name(), key, opts...)
	if err != nil {
		return nil, err
	}
	return &ActorHandle[A]{Handle: h, def: def}, nil
}

// GetOrCreate is Client.GetOrCreate for an actor defined in Go.
func GetOrCreate[A any](c *Client, def rivetkit.Def[A], key []string, opts ...ActorOption) (*ActorHandle[A], error) {
	h, err := c.GetOrCreate(def.Name(), key, opts...)
	if err != nil {
		return nil, err
	}
	return &ActorHandle[A]{Handle: h, def: def}, nil
}

// GetForID is Client.GetForID for an actor defined in Go.
func GetForID[A any](c *Client, def rivetkit.Def[A], actorID string, opts ...ActorOption) (*ActorHandle[A], error) {
	h, err := c.GetForID(def.Name(), actorID, opts...)
	if err != nil {
		return nil, err
	}
	return &ActorHandle[A]{Handle: h, def: def}, nil
}

// Create is Client.Create for an actor defined in Go.
func Create[A any](ctx context.Context, c *Client, def rivetkit.Def[A], key []string, opts ...ActorOption) (*ActorHandle[A], error) {
	h, err := c.Create(ctx, def.Name(), key, opts...)
	if err != nil {
		return nil, err
	}
	return &ActorHandle[A]{Handle: h, def: def}, nil
}

// Handle addresses one actor for stateless calls, without a Go type: the
// handle of an actor written in another language. Call it with CallRaw.
type Handle struct {
	rm        *remoteManager
	codec     codec
	params    any
	clientCtx context.Context

	mu    sync.Mutex
	query actorQuery
}

// ActorHandle is a Handle for an actor defined in Go. Call takes it together
// with one of the actor's methods, which is what ties the call's types to
// the actor.
type ActorHandle[A any] struct {
	*Handle
	def rivetkit.Def[A]
}

// Def is the definition the handle was made from.
func (h *ActorHandle[A]) Def() rivetkit.Def[A] { return h.def }

// Connect opens a stateful connection to the actor, typed like the handle.
func (h *ActorHandle[A]) Connect() *Connection[A] {
	return &Connection[A]{Conn: h.Handle.Connect(), def: h.def}
}

// Connection is a Conn to an actor defined in Go, typed like the handle it
// came from.
type Connection[A any] struct {
	*Conn
	def rivetkit.Def[A]
}

// Def is the definition the connection was made from.
func (c *Connection[A]) Def() rivetkit.Def[A] { return c.def }

func (h *Handle) currentQuery() actorQuery {
	h.mu.Lock()
	defer h.mu.Unlock()
	return h.query
}

func (h *Handle) protocolHeaders() (http.Header, error) {
	headers := make(http.Header)
	headers.Set(headerEncoding, h.codec.encoding().String())
	if h.params != nil {
		text, err := jsonCodec{}.marshal(h.params)
		if err != nil {
			return nil, fmt.Errorf("client: encode connection params: %w", err)
		}
		headers.Set(headerConnParams, string(text))
	}
	return headers, nil
}

// Action calls an action with the given argument list and returns the
// result in its wire encoding. CallRaw and Call are the typed forms.
func (h *Handle) Action(ctx context.Context, name string, args []any) (RawResult, error) {
	target, err := h.rm.gatewayTarget(ctx, h.currentQuery())
	if err != nil {
		return RawResult{}, err
	}
	body, err := encodeActionRequest(h.codec, args)
	if err != nil {
		return RawResult{}, fmt.Errorf("client: encode %s arguments: %w", name, err)
	}
	headers, err := h.protocolHeaders()
	if err != nil {
		return RawResult{}, err
	}
	resp, err := h.rm.sendRequest(ctx, target, "/action/"+percentEncode(name), http.MethodPost, headers, bytes.NewReader(body))
	if err != nil {
		return RawResult{}, err
	}
	defer resp.Body.Close()
	output, err := io.ReadAll(resp.Body)
	if err != nil {
		return RawResult{}, err
	}
	if resp.StatusCode/100 != 2 {
		if structured, ok := decodeHTTPError(h.codec, output); ok {
			return RawResult{}, structured
		}
		return RawResult{}, fmt.Errorf("client: action %s failed: %s", name, resp.Status)
	}
	raw, err := decodeActionResponse(h.codec, output)
	if err != nil {
		return RawResult{}, err
	}
	return RawResult{codec: h.codec, data: raw}, nil
}

// Resolve resolves the handle to a concrete actor and returns its id. After
// it, requests address the actor directly instead of by key.
func (h *Handle) Resolve(ctx context.Context) (string, error) {
	q := h.currentQuery()
	switch q.kind {
	case queryCreate:
		return "", errors.New("client: a create query cannot be resolved")
	case queryGetForID:
		return q.actorID, nil
	}
	actorID, err := h.rm.resolveActorID(ctx, q)
	if err != nil {
		return "", err
	}
	h.mu.Lock()
	h.query = actorQuery{kind: queryGetForID, name: q.name, actorID: actorID}
	h.mu.Unlock()
	return actorID, nil
}

// GatewayURL is the URL a plain HTTP client uses to reach the actor's
// OnRequest hook at path, through the engine gateway. The URL carries the key
// and create options of a Get or GetOrCreate handle, so the gateway resolves
// (and for GetOrCreate, creates) the actor itself. Handles from Create have
// no stable URL and fail.
func (h *Handle) GatewayURL(path string) (string, error) {
	return h.rm.gatewayURLWithPath(h.currentQuery(), normalizeFetchPath(path))
}

// WebSocketURL is the URL a websocket client dials to reach the actor's
// OnWebSocket hook at path, through the engine gateway. The client must send
// the `rivet` subprotocol, and the token and connection parameter
// subprotocols WebSocket sends.
func (h *Handle) WebSocketURL(path string) (string, error) {
	return h.rm.websocketGatewayURLWithPath(h.currentQuery(), path)
}

// Fetch sends req to the actor's OnRequest hook and returns the response.
// Only req.URL's path and query address the actor; the method, headers,
// body and context are sent as given. Streaming responses arrive as the
// actor writes them: read resp.Body incrementally and close it when done.
// It mirrors the Rust `ActorHandle::fetch`.
func (h *Handle) Fetch(req *http.Request) (*http.Response, error) {
	if req.URL == nil {
		return nil, errors.New("client: fetch request has no URL")
	}
	target, err := h.rm.gatewayTarget(req.Context(), h.currentQuery())
	if err != nil {
		return nil, err
	}
	path := normalizeFetchPath(req.URL.Path)
	if req.URL.RawQuery != "" {
		path += "?" + req.URL.RawQuery
	}
	var body io.Reader
	if req.Body != nil && req.Body != http.NoBody {
		body = req.Body
	}
	return h.rm.sendRequest(req.Context(), target, path, req.Method, req.Header, body)
}

// WebSocketOption configures Handle.WebSocket.
type WebSocketOption func(*webSocketOptions)

type webSocketOptions struct {
	params       any
	subprotocols []string
}

// WithWebSocketParams sends connection parameters the actor reads in
// OnBeforeConnect and through Conn.Params, instead of the handle's.
func WithWebSocketParams(params any) WebSocketOption {
	return func(o *webSocketOptions) { o.params = params }
}

// WithSubprotocols adds application subprotocols to the handshake.
func WithSubprotocols(protocols ...string) WebSocketOption {
	return func(o *webSocketOptions) { o.subprotocols = append(o.subprotocols, protocols...) }
}

// WebSocket opens a raw websocket to the actor's OnWebSocket hook at path,
// through the engine gateway, and returns it once the handshake is done. It
// mirrors the Rust `ActorHandle::web_socket`.
func (h *Handle) WebSocket(ctx context.Context, path string, opts ...WebSocketOption) (*websocket.Conn, error) {
	o := webSocketOptions{params: h.params}
	for _, opt := range opts {
		opt(&o)
	}
	target, err := h.rm.gatewayTarget(ctx, h.currentQuery())
	if err != nil {
		return nil, err
	}
	return h.rm.openRawWebSocket(ctx, target, path, o.params, o.subprotocols)
}

// Connect opens a stateful connection to the actor. It connects in the
// background and reconnects until Disconnect; calls made before it is
// connected wait for it.
func (h *Handle) Connect() *Conn {
	return newConn(h.clientCtx, h.rm, h.codec, h.currentQuery(), h.params)
}
