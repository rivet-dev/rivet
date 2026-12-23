// Package chatroom is a chat room Rivet Actor in Go: every room is its own
// actor with a SQLite-backed message history that clients follow in real
// time.
package chatroom

import (
	"time"

	"github.com/rivet-dev/rivetkit-go/v3/rivetkit"
)

// Message is one chat message.
type Message struct {
	Sender    string `json:"sender"`
	Text      string `json:"text"`
	Timestamp int64  `json:"timestamp"`
}

// SendMessageArgs is the argument of SendMessage.
type SendMessageArgs struct {
	Sender string `json:"sender"`
	Text   string `json:"text"`
}

// RoomStats describes a room.
type RoomStats struct {
	SentCount   uint64 `json:"sent_count"`
	StartedAtMs int64  `json:"started_at_ms"`
}

// NewMessageEvent is broadcast for every message sent.
type NewMessageEvent struct {
	Message Message `json:"message"`
}

func (NewMessageEvent) EventName() string { return "newMessage" }

// ChatRoom is one room. Messages live in SQLite; the start time is
// in-memory state that resets with every generation.
type ChatRoom struct {
	db        *rivetkit.DB
	startedAt int64
}

// NewChatRoom creates the messages table on the first start.
func NewChatRoom(ctx *rivetkit.Context) (*ChatRoom, error) {
	db := ctx.DB()
	if _, err := db.Exec(ctx, `
		CREATE TABLE IF NOT EXISTS messages (
			id INTEGER PRIMARY KEY AUTOINCREMENT,
			sender TEXT NOT NULL,
			text TEXT NOT NULL,
			timestamp INTEGER NOT NULL
		)`); err != nil {
		return nil, err
	}
	return &ChatRoom{db: db, startedAt: time.Now().UnixMilli()}, nil
}

// SendMessage stores a message and broadcasts it.
func (r *ChatRoom) SendMessage(ctx *rivetkit.Context, args SendMessageArgs) (Message, error) {
	message := Message{Sender: args.Sender, Text: args.Text, Timestamp: time.Now().UnixMilli()}
	if _, err := r.db.Exec(ctx,
		"INSERT INTO messages (sender, text, timestamp) VALUES (?, ?, ?)",
		message.Sender, message.Text, message.Timestamp); err != nil {
		return Message{}, err
	}
	if err := ctx.Emit(NewMessageEvent{Message: message}); err != nil {
		return Message{}, err
	}
	return message, nil
}

// GetHistory returns every message in order.
func (r *ChatRoom) GetHistory(ctx *rivetkit.Context, _ struct{}) ([]Message, error) {
	rows, err := r.db.Query(ctx, "SELECT sender, text, timestamp FROM messages ORDER BY id ASC")
	if err != nil {
		return nil, err
	}
	messages := make([]Message, 0, rows.Len())
	for rows.Next() {
		var message Message
		if err := rows.Scan(&message.Sender, &message.Text, &message.Timestamp); err != nil {
			return nil, err
		}
		messages = append(messages, message)
	}
	return messages, nil
}

// GetStats counts the stored messages.
func (r *ChatRoom) GetStats(ctx *rivetkit.Context, _ struct{}) (RoomStats, error) {
	var count uint64
	if err := r.db.QueryRow(ctx, "SELECT COUNT(*) FROM messages").Scan(&count); err != nil {
		return RoomStats{}, err
	}
	return RoomStats{SentCount: count, StartedAtMs: r.startedAt}, nil
}

// ChatRoomDefinition is the actor's definition: its wire name, constructor, actions and
// events.
var ChatRoomDefinition = rivetkit.Define("chatRoom", rivetkit.ActorDef[*ChatRoom]{
	New: NewChatRoom,
	Actions: rivetkit.Actions(
		rivetkit.Action((*ChatRoom).SendMessage),
		rivetkit.Action((*ChatRoom).GetHistory),
		rivetkit.Action((*ChatRoom).GetStats),
	),
	Events: rivetkit.Events(NewMessageEvent{}),
})

// Registry returns a registry serving the chat room.
func Registry() *rivetkit.Registry {
	return rivetkit.NewRegistry(ChatRoomDefinition)
}
