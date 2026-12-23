// Command client sends one message to an agent and prints the reply as it
// streams.
package main

import (
	"context"
	"fmt"
	"log"
	"os"
	"strings"
	"time"

	aiagent "github.com/rivet-dev/rivet/examples/ai-agent-go"
	"github.com/rivet-dev/rivetkit-go/v3/client"
)

func main() {
	prompt := strings.Join(os.Args[1:], " ")
	if prompt == "" {
		prompt = "Hello! What can you do?"
	}
	ctx, cancel := context.WithTimeout(context.Background(), 60*time.Second)
	defer cancel()

	cli, err := client.New("http://localhost:6420")
	if err != nil {
		log.Fatal(err)
	}
	defer cli.Close()

	agent, err := client.GetOrCreate(cli, aiagent.AgentDefinition, []string{"my-agent"})
	if err != nil {
		log.Fatal(err)
	}

	conn := agent.Connect()
	defer conn.Close()

	done := make(chan struct{}, 1)
	sub, err := client.On(ctx, conn, func(event aiagent.Response) {
		fmt.Print(event.Delta)
		if event.Done {
			fmt.Println()
			done <- struct{}{}
		}
	})
	if err != nil {
		log.Fatal(err)
	}
	defer sub.Unsubscribe(ctx)

	if _, err := client.Call(ctx, conn, (*aiagent.Agent).SendMessage, aiagent.SendMessageArgs{Content: prompt}); err != nil {
		log.Fatal(err)
	}
	select {
	case <-done:
	case <-time.After(2 * time.Second):
	}
	if err := conn.Disconnect(ctx); err != nil {
		log.Fatal(err)
	}
}
