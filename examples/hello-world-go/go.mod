module github.com/rivet-dev/rivet/examples/hello-world-go

go 1.25

require github.com/rivet-dev/rivetkit-go/v3 v3.0.0

require (
	github.com/coder/websocket v1.8.15 // indirect
	github.com/fxamacker/cbor/v2 v2.10.0 // indirect
	github.com/x448/float16 v0.8.4 // indirect
)

replace github.com/rivet-dev/rivetkit-go/v3 => ../../rivetkit-go
