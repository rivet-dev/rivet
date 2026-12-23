// Package aiagent is a minimal AI agent built on Rivet Actors in Go. Each
// conversation is its own actor that stores its history in SQLite and sends
// the full history to the model on every message, so the agent remembers
// every turn across sleep and restarts.
package aiagent

import (
	"strings"

	"github.com/rivet-dev/rivetkit-go/v3/rivetkit"
)

// Agent is one conversation. The history lives in the actor's SQLite
// database, so it survives sleep and restarts.
type Agent struct {
	db *rivetkit.DB
}

// NewAgent creates the table that holds the conversation the first time
// this actor starts.
func NewAgent(ctx *rivetkit.Context) (*Agent, error) {
	db := ctx.DB()
	if _, err := db.Exec(ctx, `
		CREATE TABLE IF NOT EXISTS messages (
			id INTEGER PRIMARY KEY AUTOINCREMENT,
			role TEXT NOT NULL,
			content TEXT NOT NULL
		)`); err != nil {
		return nil, err
	}
	return &Agent{db: db}, nil
}

// GetHistory returns the conversation in order, skipping replies whose
// stream failed before any tokens arrived.
func (a *Agent) GetHistory(ctx *rivetkit.Context, _ struct{}) ([]Message, error) {
	rows, err := a.db.Query(ctx, "SELECT id, role, content FROM messages WHERE content != '' ORDER BY id ASC")
	if err != nil {
		return nil, err
	}
	history := make([]Message, 0, rows.Len())
	for rows.Next() {
		var message Message
		if err := rows.Scan(&message.ID, &message.Role, &message.Content); err != nil {
			return nil, err
		}
		history = append(history, message)
	}
	return history, nil
}

// SendMessage stores the user's message, streams the model's reply to every
// connected client, stores the finished reply and returns it.
func (a *Agent) SendMessage(ctx *rivetkit.Context, args SendMessageArgs) (Message, error) {
	// Reject empty messages before touching the database. A user error
	// reaches clients with its code and message intact.
	content := strings.TrimSpace(args.Content)
	if content == "" {
		return Message{}, rivetkit.NewUserError("empty_message", "message content cannot be empty")
	}

	// Save the user's message and broadcast it. It is saved before calling
	// the model so the model always sees the message it is replying to, even
	// if the actor restarts mid-call.
	user, err := a.insert(ctx, "user", content)
	if err != nil {
		return Message{}, err
	}
	if err := ctx.Emit(user); err != nil {
		return Message{}, err
	}

	// Sending the full history on every call is what gives the agent memory.
	history, err := a.GetHistory(ctx, struct{}{})
	if err != nil {
		return Message{}, err
	}

	// Add an empty assistant message for the reply to stream into.
	reply, err := a.insert(ctx, "assistant", "")
	if err != nil {
		return Message{}, err
	}
	if err := ctx.Emit(reply); err != nil {
		return Message{}, err
	}

	// Broadcast each token as it arrives so clients can render the reply live.
	var text strings.Builder
	for delta, err := range streamReply(ctx, history) {
		if err != nil {
			return Message{}, err
		}
		text.WriteString(delta)
		if err := ctx.Emit(Response{MessageID: reply.ID, Delta: delta, Content: text.String()}); err != nil {
			return Message{}, err
		}
	}

	// Save the finished reply and tell clients the stream is done.
	reply.Content = text.String()
	if _, err := a.db.Exec(ctx, "UPDATE messages SET content = ? WHERE id = ?", reply.Content, reply.ID); err != nil {
		return Message{}, err
	}
	if err := ctx.Emit(Response{MessageID: reply.ID, Content: reply.Content, Done: true}); err != nil {
		return Message{}, err
	}
	return reply, nil
}

func (a *Agent) insert(ctx *rivetkit.Context, role, content string) (Message, error) {
	result, err := a.db.Exec(ctx, "INSERT INTO messages (role, content) VALUES (?, ?)", role, content)
	if err != nil {
		return Message{}, err
	}
	return Message{ID: result.LastInsertID, Role: role, Content: content}, nil
}

// AgentDefinition is the actor's definition: its wire name, constructor, actions and
// events.
var AgentDefinition = rivetkit.Define("agent", rivetkit.ActorDef[*Agent]{
	New: NewAgent,
	Actions: rivetkit.Actions(
		rivetkit.Action((*Agent).SendMessage),
		rivetkit.Action((*Agent).GetHistory),
	),
	Events: rivetkit.Events(Message{}, Response{}),
})

// Registry returns a registry serving the agent.
func Registry() *rivetkit.Registry {
	return rivetkit.NewRegistry(AgentDefinition)
}
