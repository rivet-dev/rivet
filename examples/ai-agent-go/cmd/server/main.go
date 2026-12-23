// Command server serves the agent actor until SIGINT or SIGTERM.
package main

import (
	"log"

	aiagent "github.com/rivet-dev/rivet/examples/ai-agent-go"
	// The host package links the RivetKit runtime into this binary.
	_ "github.com/rivet-dev/rivetkit-go/v3/host"
	"github.com/rivet-dev/rivetkit-go/v3/rivetkit"
)

func main() {
	if err := rivetkit.InitTracing("", false); err != nil {
		log.Fatal(err)
	}
	if err := aiagent.Registry().Start(); err != nil {
		log.Fatal(err)
	}
}
