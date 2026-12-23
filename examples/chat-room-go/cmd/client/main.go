// Command client joins a room, follows new messages and sends one.
package main

import (
	"context"
	"fmt"
	"log"
	"time"

	chatroom "github.com/rivet-dev/rivet/examples/chat-room-go"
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

	room, err := client.GetOrCreate(cli, chatroom.ChatRoomDefinition, []string{"general"})
	if err != nil {
		log.Fatal(err)
	}

	conn := room.Connect()
	defer conn.Close()
	sub, err := client.On(ctx, conn, func(event chatroom.NewMessageEvent) {
		fmt.Printf("[%s] %s\n", event.Message.Sender, event.Message.Text)
	})
	if err != nil {
		log.Fatal(err)
	}
	defer sub.Unsubscribe(ctx)

	history, err := client.Call(ctx, conn, (*chatroom.ChatRoom).GetHistory, struct{}{})
	if err != nil {
		log.Fatal(err)
	}
	fmt.Printf("%d messages so far\n", len(history))

	if _, err := client.Call(ctx, conn, (*chatroom.ChatRoom).SendMessage, chatroom.SendMessageArgs{Sender: "go", Text: "Hello from Go!"}); err != nil {
		log.Fatal(err)
	}
	stats, err := client.Call(ctx, conn, (*chatroom.ChatRoom).GetStats, struct{}{})
	if err != nil {
		log.Fatal(err)
	}
	fmt.Printf("%d messages sent since the room started\n", stats.SentCount)
	time.Sleep(200 * time.Millisecond)
	if err := conn.Disconnect(ctx); err != nil {
		log.Fatal(err)
	}
}
