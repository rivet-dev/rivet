# Hello World (Go)

A minimal example demonstrating RivetKit in Go with a real-time counter shared across multiple clients. This is the Go translation of the [`hello-world`](../hello-world) example.

## Getting Started

```sh
git clone https://github.com/rivet-dev/rivet.git
cd rivet/examples/hello-world-go
cargo build -p rivet-engine -p rivetkit-ffi
RIVET_ENGINE_BINARY_PATH=../../target/debug/rivet-engine go run ./cmd/server
```

In another terminal, call the actor:

```sh
go run ./cmd/client
```

See the [Go SDK docs](/docs/sdks/go) for creating the actor and connecting clients.

## Features

- **Persistent data**: The counter is stored in the actor's SQLite database through the actor's `DB` API
- **Real-time updates**: Counter values synchronized across all connected clients via events
- **Multiple actor instances**: Each counter key creates a separate actor instance
- **Typed Go runtime**: Actions are the actor's methods, listed in its definition, and clients call them by method expression

## Implementation

This example demonstrates the core RivetKit concepts with a simple counter:

- **Actor Definition** ([`actor.go`](https://github.com/rivet-dev/rivet/tree/main/examples/hello-world-go/actor.go)): A `counter` actor with a SQLite-backed count, an `increment` action, and a `newCount` broadcast event
- **Server** ([`cmd/server/main.go`](https://github.com/rivet-dev/rivet/tree/main/examples/hello-world-go/cmd/server/main.go)): Serves the registry until the process is stopped
- **Client** ([`cmd/client/main.go`](https://github.com/rivet-dev/rivet/tree/main/examples/hello-world-go/cmd/client/main.go)): Calls the action and subscribes to the event from another process

## Resources

Read more about [actions](/docs/actors/actions), [SQLite](/docs/actors/sqlite), and [events](/docs/actors/events).

## License

MIT
