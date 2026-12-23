package rivetkit

import (
	"context"
	"errors"
	"fmt"
	"io"
	"net/http"
	"os"
	"os/signal"
	"strconv"
	"sync"
	"syscall"

	"github.com/rivet-dev/rivetkit-go/v3/internal/abi"
)

// EngineSpawn says whether serving may start a local engine.
type EngineSpawn int

const (
	// EngineSpawnAuto starts a local engine only when no endpoint is
	// configured and none is reachable.
	EngineSpawnAuto EngineSpawn = EngineSpawn(abi.EngineSpawnAuto)
	// EngineSpawnNever only connects.
	EngineSpawnNever EngineSpawn = EngineSpawn(abi.EngineSpawnNever)
	// EngineSpawnAlways starts or reuses a local engine.
	EngineSpawnAlways EngineSpawn = EngineSpawn(abi.EngineSpawnAlways)
)

// ServeConfig configures how a registry connects to the engine. The zero
// value resolves everything from the environment (`RIVET_ENDPOINT`,
// `RIVET_NAMESPACE`, `RIVET_TOKEN`, `RIVET_POOL_NAME` and the engine
// resolver), exactly like the Rust crate's `Registry::start`.
type ServeConfig struct {
	// Endpoint of the engine, such as `http://127.0.0.1:6420`. Supports the
	// URL-auth form `https://namespace:token@host`.
	Endpoint string
	Token    string
	// Namespace defaults to `default`.
	Namespace string
	// PoolName names this process's node pool; defaults to `default`.
	PoolName string
	// EngineBinaryPath overrides the engine binary used to spawn a local
	// engine.
	EngineBinaryPath   string
	EngineSpawn        EngineSpawn
	EngineAutoDownload bool
	// EngineHost and EnginePort pin where a spawned local engine listens;
	// zero values keep the engine's defaults.
	EngineHost string
	EnginePort uint16
	// StartServices also starts the local engine's companion services with
	// the spawned engine, optionally from ServicesBinaryPath.
	StartServices      bool
	ServicesBinaryPath string
	// HandleInspectorHTTP decides whether the runtime answers inspector HTTP
	// routes itself. Nil keeps the mode default: off while serving through
	// an envoy, on in serverless mode.
	HandleInspectorHTTP *bool
}

// isZero reports whether every field is unset, in which case serving resolves
// the whole configuration from the environment.
func (c ServeConfig) isZero() bool {
	return c.Endpoint == "" && c.Token == "" && c.Namespace == "" && c.PoolName == "" &&
		c.EngineBinaryPath == "" && c.EngineSpawn == 0 && !c.EngineAutoDownload &&
		c.EngineHost == "" && c.EnginePort == 0 && !c.StartServices &&
		c.ServicesBinaryPath == "" && c.HandleInspectorHTTP == nil
}

func (c ServeConfig) abi() *abi.ServeConfig {
	if c.isZero() {
		return nil
	}
	cfg := &abi.ServeConfig{
		Version:            1,
		Endpoint:           c.Endpoint,
		Namespace:          c.Namespace,
		PoolName:           c.PoolName,
		EngineSpawn:        abi.EngineSpawn(c.EngineSpawn),
		EngineAutoDownload: c.EngineAutoDownload,
	}
	if c.Namespace == "" {
		cfg.Namespace = "default"
	}
	if c.PoolName == "" {
		cfg.PoolName = "default"
	}
	if c.Token != "" {
		token := c.Token
		cfg.Token = &token
	}
	if c.EngineBinaryPath != "" {
		path := c.EngineBinaryPath
		cfg.EngineBinaryPath = &path
	}
	if c.EngineHost != "" {
		host := c.EngineHost
		cfg.EngineHost = &host
	}
	if c.EnginePort != 0 {
		port := c.EnginePort
		cfg.EnginePort = &port
	}
	cfg.StartServices = c.StartServices
	if c.ServicesBinaryPath != "" {
		path := c.ServicesBinaryPath
		cfg.ServicesBinaryPath = &path
	}
	switch {
	case c.HandleInspectorHTTP == nil:
		cfg.HandleInspectorHTTPInRuntime = abi.TristateDefault
	case *c.HandleInspectorHTTP:
		cfg.HandleInspectorHTTPInRuntime = abi.TristateOn
	default:
		cfg.HandleInspectorHTTPInRuntime = abi.TristateOff
	}
	return cfg
}

type registeredActor struct {
	name   string
	config abi.ActorConfig
	mask   uint64
	host   func(rt abi.Runtime) abi.ActorHostFactory
}

// Registry holds the actor definitions one process serves.
type Registry struct {
	mu     sync.Mutex
	actors []registeredActor
}

// NewRegistry creates a registry serving the given definitions. Two
// definitions with the same name panic, like a duplicate route.
func NewRegistry(defs ...Definition) *Registry {
	r := &Registry{}
	for _, def := range defs {
		r.Add(def)
	}
	return r
}

// Add registers one more definition. It panics on a duplicate name.
func (r *Registry) Add(def Definition) {
	def.register(r)
}

func (r *Registry) add(a registeredActor) {
	r.mu.Lock()
	defer r.mu.Unlock()
	for _, existing := range r.actors {
		if existing.name == a.name {
			panic("rivetkit: actor " + a.name + " registered twice")
		}
	}
	r.actors = append(r.actors, a)
}

// Names lists the registered actor names in registration order.
func (r *Registry) Names() []string {
	r.mu.Lock()
	defer r.mu.Unlock()
	names := make([]string, len(r.actors))
	for i, a := range r.actors {
		names[i] = a.name
	}
	return names
}

// Server is a running registry.
type Server struct {
	rt        abi.Runtime
	registry  uint64
	factories []uint64
	names     []string
	serveDone chan error
	shutdown  sync.Once
	closeOnce sync.Once
	err       error
}

// ListenerConfig says where the serverless HTTP listener binds.
type ListenerConfig struct {
	// Host defaults to `0.0.0.0`.
	Host string
	// Port defaults to `RIVET_PORT`, or 3000 when that is unset, like the
	// Rust crate's serverless listener.
	Port int
	// PublicDir is an optional static file root served below the framework
	// routes.
	PublicDir string
}

// DefaultListener is the listener Start uses in serverless mode.
func DefaultListener() ListenerConfig {
	port := 3000
	if value := os.Getenv("RIVET_PORT"); value != "" {
		if parsed, err := strconv.Atoi(value); err == nil {
			port = parsed
		}
	}
	return ListenerConfig{Port: port}
}

func (c ListenerConfig) abi() (abi.ListenerConfig, error) {
	port := c.Port
	if port == 0 {
		port = DefaultListener().Port
	}
	if port < 0 || port > 65535 {
		return abi.ListenerConfig{}, fmt.Errorf("rivetkit: listener port %d out of range", port)
	}
	out := abi.ListenerConfig{Port: uint16(port)}
	if c.Host != "" {
		host := c.Host
		out.Host = &host
	}
	if c.PublicDir != "" {
		dir := c.PublicDir
		out.PublicDir = &dir
	}
	return out, nil
}

// prepare creates the runtime registry and registers every actor on it.
func (r *Registry) prepare() (*Server, error) {
	rt, err := abi.Default()
	if err != nil {
		return nil, err
	}
	r.mu.Lock()
	actors := append([]registeredActor(nil), r.actors...)
	r.mu.Unlock()
	if len(actors) == 0 {
		return nil, errors.New("rivetkit: registry has no actors")
	}

	registry, err := rt.RegistryNew()
	if err != nil {
		return nil, err
	}
	srv := &Server{rt: rt, registry: registry, serveDone: make(chan error, 1)}
	for _, a := range actors {
		factory, err := rt.ActorFactoryNew(a.config, a.mask)
		if err != nil {
			srv.release()
			return nil, fmt.Errorf("rivetkit: actor %s: %w", a.name, err)
		}
		srv.factories = append(srv.factories, factory)
		srv.names = append(srv.names, a.name)
		rt.RegisterHost(a.name, a.host(rt))
		if err := rt.RegistryRegister(registry, a.name, factory); err != nil {
			srv.release()
			return nil, fmt.Errorf("rivetkit: register %s: %w", a.name, err)
		}
	}
	return srv, nil
}

// Launch connects to the engine, registers every actor and returns once the
// node is ready to receive actors. A zero ServeConfig resolves from the
// environment.
func (r *Registry) Launch(ctx context.Context, cfg ServeConfig) (*Server, error) {
	srv, err := r.prepare()
	if err != nil {
		return nil, err
	}
	rt, registry := srv.rt, srv.registry

	go func() {
		_, err := rt.RegistryOp(context.Background(), func(tag uint64) error {
			return rt.RegistryServe(registry, cfg.abi(), tag)
		})
		srv.serveDone <- err
	}()
	if _, err := rt.RegistryOp(ctx, func(tag uint64) error {
		return rt.RegistryWaitReady(registry, tag)
	}); err != nil {
		_ = srv.Shutdown(context.Background())
		return nil, fmt.Errorf("rivetkit: waiting for the engine: %w", err)
	}
	return srv, nil
}

// LaunchServerless runs the serverless HTTP listener: the engine starts
// actors by calling it, and the first such request connects an envoy that
// is cached for the process. It returns once the listener is running. This
// is the Rust crate's `into_serverless_runtime` plus serverless listener.
func (r *Registry) LaunchServerless(cfg ServeConfig, listener ListenerConfig) (*Server, error) {
	listenerCfg, err := listener.abi()
	if err != nil {
		return nil, err
	}
	srv, err := r.prepare()
	if err != nil {
		return nil, err
	}
	rt, registry := srv.rt, srv.registry
	go func() {
		_, err := rt.RegistryOp(context.Background(), func(tag uint64) error {
			return rt.RegistryServeListener(registry, listenerCfg, cfg.abi(), tag)
		})
		srv.serveDone <- err
	}()
	return srv, nil
}

// Handler is the serverless registry as an http.Handler, for a process that
// runs its own HTTP server: mount it where the engine's serverless URL
// points. Requests the registry does not own get a 404 from it, so mount it
// under its own path or in front of a fallback. Shut it down when the
// server stops so the cached envoy drains.
type Handler struct {
	srv *Server
	cfg *abi.ServeConfig
}

// Handler builds the registry for serverless mode and returns its HTTP
// handler. A zero ServeConfig resolves from the environment.
func (r *Registry) Handler(cfg ServeConfig) (*Handler, error) {
	srv, err := r.prepare()
	if err != nil {
		return nil, err
	}
	return &Handler{srv: srv, cfg: cfg.abi()}, nil
}

// ServeHTTP forwards the request to the runtime and streams the response.
func (h *Handler) ServeHTTP(w http.ResponseWriter, req *http.Request) {
	rt := h.srv.rt
	body, err := io.ReadAll(req.Body)
	if err != nil {
		http.Error(w, "read request body: "+err.Error(), http.StatusBadRequest)
		return
	}
	scheme := "http"
	if req.TLS != nil {
		scheme = "https"
	}
	url := scheme + "://" + req.Host + req.URL.RequestURI()
	headers := make([]abi.Header, 0, len(req.Header))
	for name, values := range req.Header {
		for _, value := range values {
			headers = append(headers, abi.Header{Name: name, Value: value})
		}
	}

	// The runtime's cancel token follows the request context so a client
	// that leaves aborts the in-flight start or stream.
	cancel, err := rt.CancelNew()
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	defer func() { _ = rt.CancelRelease(cancel) }()
	stopWatch := context.AfterFunc(req.Context(), func() { _ = rt.CancelCancel(cancel) })
	defer stopWatch()

	result, err := rt.Op(req.Context(), func(tag uint64) error {
		return rt.RegistryServerlessRequest(h.srv.registry, h.cfg, req.Method, url, headers, body, cancel, tag)
	})
	if err != nil {
		http.Error(w, err.Error(), http.StatusBadGateway)
		return
	}
	bodyHandle := result.Handle
	defer func() { _ = rt.BodyRelease(bodyHandle) }()

	for _, header := range result.Response.Headers {
		w.Header().Add(header.Name, header.Value)
	}
	w.WriteHeader(result.Response.Status)
	flusher, _ := w.(http.Flusher)
	for {
		chunk, err := rt.Op(req.Context(), func(tag uint64) error {
			return rt.BodyRead(bodyHandle, tag)
		})
		if err != nil || !chunk.HasBytes {
			// A stream error ends the body early; the head is already sent,
			// so the client sees a truncated transfer, as with net/http.
			return
		}
		if _, err := w.Write(chunk.Bytes); err != nil {
			return
		}
		if flusher != nil {
			flusher.Flush()
		}
	}
}

// Shutdown drains the cached envoy and releases the registry.
func (h *Handler) Shutdown(ctx context.Context) error {
	var err error
	h.srv.shutdown.Do(func() {
		_, err = h.srv.rt.RegistryOp(ctx, func(tag uint64) error {
			return h.srv.rt.RegistryShutdown(h.srv.registry, tag)
		})
		h.srv.release()
	})
	return err
}

// Wait blocks until serving ends and returns why.
func (s *Server) Wait() error {
	s.closeOnce.Do(func() {
		s.err = <-s.serveDone
		s.release()
	})
	return s.err
}

// Shutdown stops serving gracefully: actors are stopped, the engine is
// told, and Wait returns.
func (s *Server) Shutdown(ctx context.Context) error {
	var err error
	s.shutdown.Do(func() {
		_, err = s.rt.RegistryOp(ctx, func(tag uint64) error {
			return s.rt.RegistryShutdown(s.registry, tag)
		})
	})
	if err != nil {
		return err
	}
	return s.Wait()
}

// PrometheusMetrics renders the runtime's metrics in the Prometheus text
// format.
func (s *Server) PrometheusMetrics() ([]byte, error) {
	return s.rt.RegistryMetrics(s.registry)
}

// ActiveActorCount is the number of actor generations currently running.
func (s *Server) ActiveActorCount() (int, error) {
	return s.rt.RegistryActiveActorCount(s.registry)
}

func (s *Server) release() {
	for _, name := range s.names {
		s.rt.UnregisterHost(name)
	}
	s.names = nil
	for _, factory := range s.factories {
		_ = s.rt.ActorFactoryRelease(factory)
	}
	s.factories = nil
	if s.registry != 0 {
		_ = s.rt.RegistryRelease(s.registry)
		s.registry = 0
	}
}

// Serve runs the registry until ctx is cancelled or serving ends, with
// configuration from the environment.
func (r *Registry) Serve(ctx context.Context) error {
	return r.ServeWithConfig(ctx, ServeConfig{})
}

// ServeWithConfig runs the registry until ctx is cancelled or serving ends.
func (r *Registry) ServeWithConfig(ctx context.Context, cfg ServeConfig) error {
	srv, err := r.Launch(ctx, cfg)
	if err != nil {
		return err
	}
	done := make(chan error, 1)
	go func() { done <- srv.Wait() }()
	select {
	case err := <-done:
		return err
	case <-ctx.Done():
		return srv.Shutdown(context.Background())
	}
}

// ServeServerless runs the serverless listener until ctx is cancelled or
// it ends.
func (r *Registry) ServeServerless(ctx context.Context, cfg ServeConfig, listener ListenerConfig) error {
	srv, err := r.LaunchServerless(cfg, listener)
	if err != nil {
		return err
	}
	done := make(chan error, 1)
	go func() { done <- srv.Wait() }()
	select {
	case err := <-done:
		return err
	case <-ctx.Done():
		return srv.Shutdown(context.Background())
	}
}

// Start serves with configuration from the environment until SIGINT or
// SIGTERM, then shuts down gracefully. It is the entry point of a server
// binary. `RIVETKIT_RUNTIME_MODE=serverless` runs the serverless listener
// on DefaultListener instead of connecting an envoy, like the Rust crate's
// `Registry::start`. The program must import
// github.com/rivet-dev/rivetkit-go/v3/host to link the runtime.
func (r *Registry) Start() error {
	return r.StartWithConfig(ServeConfig{})
}

// StartWithConfig is Start with an explicit configuration.
func (r *Registry) StartWithConfig(cfg ServeConfig) error {
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	if abi.ServerlessModeFromEnv != nil && abi.ServerlessModeFromEnv() {
		return r.ServeServerless(ctx, cfg, DefaultListener())
	}
	return r.ServeWithConfig(ctx, cfg)
}
