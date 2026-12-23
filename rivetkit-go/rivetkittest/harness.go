// Package rivetkittest runs actors against a local engine from Go tests, the
// way the Rust `rivetkit::test` module does: Setup spawns or reuses a local
// engine, serves the registry in a private node pool, and returns a client
// whose calls retry the transient errors of a starting actor.
package rivetkittest

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"syscall"
	"testing"
	"time"

	"github.com/rivet-dev/rivetkit-go/v3/client"
	_ "github.com/rivet-dev/rivetkit-go/v3/host"
	"github.com/rivet-dev/rivetkit-go/v3/rivetkit"
)

const (
	endpoint     = "http://127.0.0.1:6420"
	token        = "default"
	namespace    = "default"
	readyTimeout = 60 * time.Second
	// retryFor bounds the retries of a call that hits a starting actor.
	retryFor = 30 * time.Second
)

var poolSeq atomic.Uint64

// Harness is a registry served for one test.
type Harness struct {
	t      testing.TB
	server *rivetkit.Server
	client *client.Client
	pool   string
}

// Setup serves reg on a local engine and returns the harness. Shutdown is
// registered with t.Cleanup.
func Setup(t testing.TB, reg *rivetkit.Registry) *Harness {
	t.Helper()
	pool := fmt.Sprintf("rivetkit-go-test-%d-%d", os.Getpid(), poolSeq.Add(1))
	cfg := rivetkit.ServeConfig{
		Endpoint:    endpoint,
		Token:       token,
		Namespace:   namespace,
		PoolName:    pool,
		EngineSpawn: rivetkit.EngineSpawnAlways,
	}
	ctx, cancel := context.WithTimeout(context.Background(), readyTimeout)
	defer cancel()
	// Packages test in separate processes, so engine bring-up is serialized
	// with a file lock rather than a package-level mutex.
	unlock := lockEngine(t)
	server, err := reg.Launch(ctx, cfg)
	unlock()
	if err != nil {
		t.Fatalf("rivetkittest: launch registry: %v", err)
	}
	cli, err := client.New(endpoint, client.WithToken(token), client.WithNamespace(namespace), client.WithPool(pool))
	if err != nil {
		_ = server.Shutdown(context.Background())
		t.Fatalf("rivetkittest: create client: %v", err)
	}
	t.Cleanup(func() {
		_ = cli.Close()
		ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
		defer cancel()
		if err := server.Shutdown(ctx); err != nil {
			t.Logf("rivetkittest: shutdown: %v", err)
		}
	})
	return &Harness{t: t, server: server, client: cli, pool: pool}
}

func lockEngine(t testing.TB) func() {
	t.Helper()
	path := filepath.Join(os.TempDir(), "rivetkit-go-engine.lock")
	file, err := os.OpenFile(path, os.O_CREATE|os.O_RDWR, 0o644)
	if err != nil {
		t.Fatalf("rivetkittest: open engine lock: %v", err)
	}
	if err := syscall.Flock(int(file.Fd()), syscall.LOCK_EX); err != nil {
		_ = file.Close()
		t.Fatalf("rivetkittest: lock engine: %v", err)
	}
	return func() {
		_ = syscall.Flock(int(file.Fd()), syscall.LOCK_UN)
		_ = file.Close()
	}
}

// Client is the client connected to the harness's pool.
func (h *Harness) Client() *client.Client { return h.client }

// Server is the running registry.
func (h *Harness) Server() *rivetkit.Server { return h.server }

// Pool is the node pool name the harness serves in.
func (h *Harness) Pool() string { return h.pool }

// Actor returns a fresh actor of def: with no key given, a unique one, so
// each run starts clean. The result is a client.Target for def's actor type,
// so client.Call takes it directly, with the transient errors of a starting
// actor retried.
func Actor[A any](h *Harness, def rivetkit.Def[A], key ...string) *TestActor[A] {
	h.t.Helper()
	if len(key) == 0 {
		key = []string{fmt.Sprintf("%s-%d-%d", def.Name(), os.Getpid(), time.Now().UnixNano())}
	}
	return ActorWithOptions(h, def, key)
}

// ActorWithOptions returns the actor of def with an explicit key and
// creation options.
func ActorWithOptions[A any](h *Harness, def rivetkit.Def[A], key []string, opts ...client.ActorOption) *TestActor[A] {
	h.t.Helper()
	handle, err := client.GetOrCreate(h.client, def, key, opts...)
	if err != nil {
		h.t.Fatalf("rivetkittest: actor handle: %v", err)
	}
	return &TestActor[A]{t: h.t, handle: handle}
}

// TestActor is a test handle whose calls retry the transient errors of an
// actor that is still starting. It is a client.Target, so client.Call takes
// it directly.
type TestActor[A any] struct {
	t      testing.TB
	handle *client.ActorHandle[A]
}

// Handle is the underlying client handle, without retries.
func (a *TestActor[A]) Handle() *client.ActorHandle[A] { return a.handle }

// Def is the definition the actor was made from.
func (a *TestActor[A]) Def() rivetkit.Def[A] { return a.handle.Def() }

// Connect opens a connection; it is closed with the test.
func (a *TestActor[A]) Connect() *client.Connection[A] {
	a.t.Helper()
	conn := a.handle.Connect()
	a.t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = conn.Disconnect(ctx)
	})
	return conn
}

// Action calls an action, retrying transient startup errors.
func (a *TestActor[A]) Action(ctx context.Context, name string, args []any) (client.RawResult, error) {
	deadline := time.Now().Add(retryFor)
	delay := 100 * time.Millisecond
	for {
		result, err := a.handle.Action(ctx, name, args)
		if err == nil || !isTransient(err) || time.Now().After(deadline) {
			return result, err
		}
		select {
		case <-ctx.Done():
			return client.RawResult{}, ctx.Err()
		case <-time.After(delay):
		}
		if delay < 2*time.Second {
			delay *= 2
		}
	}
}

// isTransient matches the errors the Rust test helper retries: the actor
// is still being placed or the pool has no node yet.
func isTransient(err error) bool {
	var e *client.Error
	if errors.As(err, &e) {
		switch e.Code {
		case "actor_ready_timeout", "no_runner_config_configured", "actor_not_ready":
			return true
		}
	}
	text := err.Error()
	return strings.Contains(text, "503") || strings.Contains(text, "actor_ready_timeout")
}

// Names lists a definition's wire names, `action:<name>` and `event:<name>`
// in definition order, for a snapshot test that catches a renamed method
// changing the protocol.
func Names(def rivetkit.Definition) []string {
	var names []string
	for _, action := range def.ActionNames() {
		names = append(names, "action:"+action)
	}
	for _, event := range def.EventNames() {
		names = append(names, "event:"+event)
	}
	return names
}
