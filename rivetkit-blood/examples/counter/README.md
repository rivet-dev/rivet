# Counter

The smallest Rivet Actor: one number, one action and one event.

It shows a Blood service turned into an actor with `@derive(rivet.Actor)`, a layer that implements it, one row in the actor's own SQLite database, a typed error, a live event, and an actor that sleeps and wakes with its data.

## Run it

Do the setup and step 1 of [Try it](../../README.md#try-it) once first. Then, from `rivetkit-blood/`, start the server:

```sh
RIVETKIT_ENGINE_AUTO_DOWNLOAD=1 blood run counter.main
```

In a second terminal, run the client:

```sh
blood run counter.client
```

It walks through the counter and ends by itself:

```text
== 1. Add 1 three times on actor key demo-1798027225460
   count: 1
   count: 2
   count: 3
== 2. A second key is a separate actor with its own count
   count: 1
== 3. A typed error: a negative amount is refused
   user.negative_amount: the amount must not be negative, got -5
== 4. Connect, and hear about a change as it happens
   countChanged: 4
== 5. Wait 5 seconds: the actor sleeps, then the next call wakes it
   count: 5
```

## Read the code

1. `actors/api.blood`: the action, its typed error and its event. Start here.
2. `actors/live.blood`: the implementation, the table and the sleep setting.
3. `actors/main.blood`: the program that serves it.
4. `client/main.blood`: a program that calls the actor, then connects and waits for `countChanged`.
5. `actors/counter_tests.blood`: the counter tested with no Engine.
