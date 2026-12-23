// Command server serves the chat room actor until SIGINT or SIGTERM.
package main

import (
	"log"

	chatroom "github.com/rivet-dev/rivet/examples/chat-room-go"
	// The host package links the RivetKit runtime into this binary.
	_ "github.com/rivet-dev/rivetkit-go/v3/host"
	"github.com/rivet-dev/rivetkit-go/v3/rivetkit"
)

func main() {
	if err := rivetkit.InitTracing("", false); err != nil {
		log.Fatal(err)
	}
	if err := chatroom.Registry().Start(); err != nil {
		log.Fatal(err)
	}
}
