# Reminders

A reminder that fires even if the actor is asleep or the server restarted.

It shows a durable schedule that wakes a sleeping Rivet Actor, typed scheduling with `Reminders.after(delay_ms).fire(...)`, cancelling a scheduled call, and an action only the schedule can run, marked with `@rivet.internal()`.

## Run it

Do the setup and step 1 of [Try it](../../README.md#try-it) once first. Then, from `rivetkit-blood/`, start the server:

```sh
RIVETKIT_ENGINE_AUTO_DOWNLOAD=1 blood run reminders.main
```

In a second terminal, set a reminder, list them all, or cancel one by its number:

```sh
blood run reminders.client -- 15 stand up
blood run reminders.client
blood run reminders.client -- cancel 1
```

Setting one prints `ok: #1 "stand up" in 15 seconds`. If you do not cancel it, listing it after it fired prints:

```text
#1 stand up    fired 2 seconds ago
```

Watch the server while you wait. The actor sleeps after 3 seconds, and the schedule wakes it when the reminder is due:

```text
reminders: sleep
reminders: wake
reminders: fire (scheduled)
```

You can also stop the server and start it again before then. A first argument such as `@take2` uses another actor, which starts with no reminders.

## Read the code

1. `actors/api.blood`: the three actions callers have, and `fire`, which only the schedule can run. Start here.
2. `actors/live.blood`: the implementation. A reminder is one row in SQLite and one scheduled call.
3. `actors/main.blood`: the program that serves it.
4. `client/main.blood`: a client that sets, lists and cancels reminders.
5. `actors/reminders_tests.blood`: the reminders tested with no Engine.
