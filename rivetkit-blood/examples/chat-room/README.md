# Chat room

A room with live messages, a second actor that moderates them, and a scheduled welcome.

It shows events that reach every connected client, connection parameters and presence, a before-connect hook that can refuse a client, a durable schedule, an action only that schedule can run, and one Rivet Actor calling another. The client sends and receives at the same time with Blood's `race`.

## Run it

Do the setup and step 1 of [Try it](../../README.md#try-it) once first. Then, from `rivetkit-blood/`, start the server:

```sh
RIVETKIT_ENGINE_AUTO_DOWNLOAD=1 blood run chat_room.main
```

In a second terminal, join as Ada:

```sh
blood run chat_room.client -- Ada
```

In a third, join as Bob, then type in either one:

```sh
blood run chat_room.client -- Bob
```

If Bob types `hi ada`, Ada's terminal looks like this. The welcomes come 5 seconds after each person joins, and your own messages are not repeated:

```text
joined lobby as Ada (1 member)
Room: Welcome, Ada!
Bob: hi ada
Room: Welcome, Bob!
```

- A second name picks another room: `blood run chat_room.client -- Ada kitchen`.
- The name `Room` belongs to the room itself, so joining with it fails with `user.reserved_name`.
- The moderator refuses a message with the word `spam` or `scam`, and the sender sees `user.banned_word`.

## Read the code

1. `actors/api.blood`: the actions, errors, events and hooks. Start here.
2. `actors/live.blood`: the implementation.
3. `actors/moderator/`: the second actor, which reviews the messages of every room.
4. `actors/main.blood`: the program that serves both.
5. `client/main.blood`: a client that connects and prints each message as it arrives.
6. `actors/chat_room_tests.blood`: the room tested with no Engine.
