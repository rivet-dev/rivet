# Order state machine

An order that moves from placed to delivered, and cancels itself if nobody pays.

It shows a state machine written as one pure Blood function, a transaction that saves the order, its history and any refund together, a durable payment timer, an action only that timer can run, and a check of the rules in every state an order can reach.

## Run it

Do the setup and step 1 of [Try it](../../README.md#try-it) once first. Then, from `rivetkit-blood/`, start the server:

```sh
RIVETKIT_ENGINE_AUTO_DOWNLOAD=1 blood run order.main
```

In a second terminal, run the client:

```sh
blood run order.client
```

It walks through two orders and ends by itself after a little more than 31 seconds:

```text
== 1. Place order demo-1798027225447
   the order is awaiting payment, refunds: 0
== 2. Ship it before it is paid: refused
   user.not_allowed: an order that is awaiting payment cannot be shipped
== 3. Pay, then cancel: one refund
   the order is being packed, refunds: 0
   the order is cancelled, reason: by_customer, refunds: 1
== 4. A second order: its payment timer is internal
   the order is awaiting payment, refunds: 0
   actor.action_not_found: order has no action named paymentTimer
== 5. Wait 31 seconds without paying: it cancels itself
   the order is cancelled, reason: payment_expired, refunds: 0
   history: place, paymentTimer
```

## Read the code

1. `actors/machine.blood`: the rules. Start here.
2. `actors/types.blood`: the phases, events and effects. Data that exists in one phase lives in that phase: only an order in transit has a tracking code.
3. `actors/api.blood`: the actions, events and errors.
4. `actors/live.blood`: the actor. In one transaction it loads the order, asks the state machine and saves the result. Then it broadcasts and does the effects. A payment timer that fires after the order was paid changes nothing.
5. `actors/main.blood`, `client/main.blood`: the server and the client.
6. `actors/machine_tests.blood`, `actors/order_tests.blood`: the rules, and the names and errors callers see.
7. `actors/model_tests.blood`: tries every event in every state an order can reach and checks five rules in each, such as "a cancelled paid order is refunded".

`actors/model_tests.blood` generates this chart, and `./test.sh --show-output` prints it:

```mermaid
stateDiagram-v2
    %% suite: order
    %% verdict: PROVED order (8 states, 14 edges, depth 5)
    state "NotPlaced" as NotPlaced
    state "AwaitingPayment" as AwaitingPayment
    state "Packing" as Packing
    state "InTransit" as InTransit
    state "Delivered" as Delivered
    state "Cancelled" as Cancelled
    [*] --> NotPlaced
    NotPlaced --> AwaitingPayment : place
    NotPlaced --> NotPlaced : paymentTimer
    AwaitingPayment --> Packing : pay
    AwaitingPayment --> Cancelled : cancel
    AwaitingPayment --> Cancelled : paymentTimer
    Packing --> InTransit : ship
    Packing --> Cancelled : cancel
    Packing --> Packing : paymentTimer
    Cancelled --> Cancelled : paymentTimer
    InTransit --> Delivered : deliver
    InTransit --> InTransit : paymentTimer
    Delivered --> Delivered : paymentTimer
```
