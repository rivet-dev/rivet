# Chat Room (Go)

Example project demonstrating real-time messaging and SQLite-backed actor data in Go. This is the Go translation of the [`chat-room`](../chat-room) example.

## Getting Started

```sh
git clone https://github.com/rivet-dev/rivet.git
cd rivet/examples/chat-room-go
cargo build -p rivet-engine -p rivetkit-ffi
RIVET_ENGINE_BINARY_PATH=../../target/debug/rivet-engine go run ./cmd/server
```

In another terminal, join the room:

```sh
go run ./cmd/client
```

See the [Go SDK docs](/docs/sdks/go) for creating the actor and connecting clients.

## Features

- **Real-time messaging**: Broadcast messages to all connected clients instantly
- **Persistent chat history**: Messages stored in actor SQLite across restarts
- **Room stats**: Message counts are derived from the SQLite message history
- **Multiple chat rooms**: Each room key is a separate actor instance with isolated data
- **Event-driven architecture**: Use actor events to push updates to clients in real-time

## Implementation

The chat room demonstrates core Rivet Actor patterns for real-time communication:

- **Actor Definition** ([`actor.go`](https://github.com/rivet-dev/rivet/tree/main/examples/chat-room-go/actor.go)): Defines the `chatRoom` actor with SQLite-backed message history and stats, `sendMessage` / `getHistory` / `getStats` actions, and a `newMessage` event
- **Client** ([`cmd/client/main.go`](https://github.com/rivet-dev/rivet/tree/main/examples/chat-room-go/cmd/client/main.go)): Follows the room over a connection and sends a message

## Resources

Read more about [actions](/docs/actors/actions), [SQLite](/docs/actors/sqlite), and [events](/docs/actors/events).

## License

MIT
