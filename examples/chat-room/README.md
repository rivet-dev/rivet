# Chat Room

Example project demonstrating real-time messaging and actor state management.

## Getting Started

Use pnpm for workspace dependencies and Rust to build the native bindings and matching Rivet Engine.

```sh
git clone https://github.com/rivet-dev/rivet.git
cd rivet
pnpm install
pnpm build --filter='chat-room^...'
cargo build -p rivet-engine
export RIVET_ENGINE_BINARY="$PWD/target/debug/rivet-engine"
cd examples/chat-room
pnpm run dev
```


## Features

- **Real-time messaging**: Broadcast messages to all connected clients instantly
- **Persistent chat history**: Messages automatically saved in actor state across restarts
- **Multiple chat rooms**: Each room is a separate actor instance with isolated state
- **Event-driven architecture**: Use actor events to push updates to clients in real-time

## Implementation

The chat room demonstrates core Rivet Actor patterns for real-time communication:

- **Actor Definition** ([`src/backend/registry.ts`](https://github.com/rivet-dev/rivet/tree/main/examples/chat-room/src/backend/registry.ts)): Defines the `chatRoom` actor with message history state and actions for sending messages and retrieving history

## Resources

Read more about [actions](/docs/actors/actions), [state](/docs/actors/state), and [events](/docs/actors/events).

## License

MIT
