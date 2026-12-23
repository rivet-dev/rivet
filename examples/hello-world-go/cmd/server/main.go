// Command server serves the counter actor until SIGINT or SIGTERM.
package main

import (
	"log"

	helloworld "github.com/rivet-dev/rivet/examples/hello-world-go"
	// The host package links the RivetKit runtime into this binary.
	_ "github.com/rivet-dev/rivetkit-go/v3/host"
	"github.com/rivet-dev/rivetkit-go/v3/rivetkit"
)

func main() {
	if err := rivetkit.InitTracing("", false); err != nil {
		log.Fatal(err)
	}
	if err := helloworld.Registry().Start(); err != nil {
		log.Fatal(err)
	}
}
