# AI Agent (Go)

A minimal AI agent built with RivetKit in Go. Each conversation is its own Rivet Actor that stores its history in SQLite and sends the full history to the model on every message, so the agent remembers every turn across sleep and restarts.

## Getting Started

```sh
git clone https://github.com/rivet-dev/rivet.git
cd rivet/examples/ai-agent-go
cargo build -p rivet-engine -p rivetkit-ffi
OPENAI_API_KEY=sk-... RIVET_ENGINE_BINARY_PATH=../../target/debug/rivet-engine go run ./cmd/server
```

In another terminal, talk to the agent:

```sh
go run ./cmd/client "What is a Rivet Actor?"
```

See the [Go SDK docs](/docs/sdks/go) for connecting clients.

## Prerequisites

- An OpenAI API key in `OPENAI_API_KEY`. Set `OPENAI_BASE_URL` to use another OpenAI-compatible API.

## Features

- **One actor per conversation**: Each agent key gets its own actor and its own history
- **Persistent memory**: Every user and assistant turn is stored in the actor's SQLite database
- **Streaming replies**: Each token is broadcast as a `response` event with the reply so far, and each new message as a `messageAdded` event
- **Structured errors**: An empty message is rejected with a user error that clients can match by code

## Implementation

- **Actor Definition** ([`agent.go`](https://github.com/rivet-dev/rivet/tree/main/examples/ai-agent-go/agent.go)): The `agent` actor and its `sendMessage` and `getHistory` actions
- **Model Call** ([`helpers.go`](https://github.com/rivet-dev/rivet/tree/main/examples/ai-agent-go/helpers.go)): The streaming Chat Completions request made with the official [`openai-go`](https://pkg.go.dev/github.com/openai/openai-go) SDK

## Resources

Read more about [actions](/docs/actors/actions), [SQLite](/docs/actors/sqlite), and [events](/docs/actors/events).

## License

MIT
