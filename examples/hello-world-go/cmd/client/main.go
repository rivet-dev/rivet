// Command client calls the counter actor through a running engine.
package main

import (
	"context"
	"fmt"
	"log"
	"time"

	helloworld "github.com/rivet-dev/rivet/examples/hello-world-go"
	"github.com/rivet-dev/rivetkit-go/v3/client"
)

func main() {
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	cli, err := client.New("http://localhost:6420")
	if err != nil {
		log.Fatal(err)
	}
	defer cli.Close()

	// The handle is typed by the actor, so only Counter methods can be
	// called on it.
	counter, err := client.GetOrCreate(cli, helloworld.CounterDefinition, []string{"my-counter"})
	if err != nil {
		log.Fatal(err)
	}

	count, err := client.Call(ctx, counter, (*helloworld.Counter).Increment, helloworld.IncrementArgs{Amount: 3})
	if err != nil {
		log.Fatal(err)
	}
	fmt.Println("New count:", count)

	conn := counter.Connect()
	defer conn.Close()

	got := make(chan int64, 1)
	sub, err := client.On(ctx, conn, func(event helloworld.NewCountEvent) {
		select {
		case got <- event.Count:
		default:
		}
	})
	if err != nil {
		log.Fatal(err)
	}
	defer sub.Unsubscribe(ctx)

	if _, err := client.Call(ctx, conn, (*helloworld.Counter).Increment, helloworld.IncrementArgs{Amount: 1}); err != nil {
		log.Fatal(err)
	}
	select {
	case n := <-got:
		fmt.Println("Count changed:", n)
	case <-ctx.Done():
		log.Fatal(ctx.Err())
	}
	if err := conn.Disconnect(ctx); err != nil {
		log.Fatal(err)
	}
}
