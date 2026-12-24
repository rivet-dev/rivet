# Multiplayer agent

An AI agent that several people talk to at once. Its tools call the order actors from the [order example](../order-machine).

It shows a model loop that runs inside a Rivet Actor, a conversation kept in the actor's SQLite database, live turns for everyone connected, tools that call other actors, and a derive of its own: `@derive(llm.Tools)` turns a Blood service into tools a model can use.

## Run it

You need a model key in `ANTHROPIC_API_KEY`. Do the setup and step 1 of [Try it](../../README.md#try-it) once first. Then, from `rivetkit-blood/`, start the server:

```sh
export ANTHROPIC_API_KEY=...
RIVETKIT_ENGINE_AUTO_DOWNLOAD=1 blood run multiplayer_agent.main
```

In a second terminal, run the client:

```sh
blood run multiplayer_agent.client -- Ada
```

Run it again as `Bob` in a third terminal, and both people share one conversation. Try "order a lamp for me". Everyone sees the turns as they happen. The agent's words and the order's name will differ:

```text
talking to the agent in lobby as Ada
order a lamp for me
agent calls place_order {"item":"lamp"}
agent: Your lamp is ordered. You have 30 seconds to pay.
```

A second name picks another conversation. The agent finishes one message before it starts the next. Without a key it answers `user.llm_unavailable`.

## Read the code

1. `actors/live.blood`: the actor and its loop. Start here. Every turn is saved before the next step starts.
2. `actors/tools.blood`: three tools, each one a call to an order actor. A refusal goes back to the model, which explains it.
3. `actors/llm_tools.blood`: the derive. A doc comment becomes the tool's description, and the input struct its schema.
4. `actors/llm.blood`: the model as a service, with the real API and a scripted stand-in for tests.
5. `actors/api.blood`, `actors/main.blood`: what callers can ask the agent, and the program.
6. `client/main.blood`: a client that connects and prints each turn as it arrives.
7. `actors/agent_tests.blood`: whole turns with a tool call, with no network and no key.
