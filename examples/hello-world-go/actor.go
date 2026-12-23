// Package helloworld is a minimal Rivet Actor in Go: a counter stored in the
// actor's SQLite database, shared by every client in real time.
package helloworld

import (
	"github.com/rivet-dev/rivetkit-go/v3/rivetkit"
)

// IncrementArgs is the argument of Increment.
type IncrementArgs struct {
	Amount int64 `json:"amount"`
}

// NewCountEvent is broadcast after every increment. The payload type names
// the event, so clients subscribe with the type alone.
type NewCountEvent struct {
	Count int64 `json:"count"`
}

func (NewCountEvent) EventName() string { return "newCount" }

// Counter is one actor instance. Durable data lives in the actor's SQLite
// database; the struct only holds the handle to it.
type Counter struct {
	db *rivetkit.DB
}

// NewCounter creates the table on the first start and returns the instance.
func NewCounter(ctx *rivetkit.Context) (*Counter, error) {
	db := ctx.DB()
	// An Exec with no parameters runs a multi-statement script.
	if _, err := db.Exec(ctx, `
		CREATE TABLE IF NOT EXISTS counter (id INTEGER PRIMARY KEY, count INTEGER NOT NULL);
		INSERT OR IGNORE INTO counter (id, count) VALUES (0, 0);`); err != nil {
		return nil, err
	}
	return &Counter{db: db}, nil
}

// Increment adds to the count and broadcasts the new value. Clients call it
// as `increment`.
func (c *Counter) Increment(ctx *rivetkit.Context, args IncrementArgs) (int64, error) {
	var count int64
	err := c.db.QueryRow(ctx,
		"UPDATE counter SET count = count + ? WHERE id = 0 RETURNING count", args.Amount).Scan(&count)
	if err != nil {
		return 0, err
	}
	return count, ctx.Emit(NewCountEvent{Count: count})
}

// GetCount reads the count. It takes no argument, so its parameter is the
// empty struct.
func (c *Counter) GetCount(ctx *rivetkit.Context, _ struct{}) (int64, error) {
	var count int64
	err := c.db.QueryRow(ctx, "SELECT count FROM counter WHERE id = 0").Scan(&count)
	return count, err
}

// CounterDefinition is the actor's definition: its wire name, constructor, actions and
// events. Clients import it to address the actor and type their calls.
var CounterDefinition = rivetkit.Define("counter", rivetkit.ActorDef[*Counter]{
	New: NewCounter,
	Actions: rivetkit.Actions(
		rivetkit.Action((*Counter).Increment),
		rivetkit.Action((*Counter).GetCount),
	),
	Events: rivetkit.Events(NewCountEvent{}),
})

// Registry returns a registry serving the counter.
func Registry() *rivetkit.Registry {
	return rivetkit.NewRegistry(CounterDefinition)
}
