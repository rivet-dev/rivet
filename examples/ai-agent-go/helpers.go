package aiagent

// Messages, events and the streaming model call shared with clients, the
// counterpart of the Rust example's helpers module.

import (
	"context"
	"iter"

	"github.com/openai/openai-go"
)

const (
	model        = openai.ChatModelGPT4oMini
	systemPrompt = "You are a helpful assistant living inside a Rivet Actor. Keep replies short."
)

// Message is one turn of the conversation. It is also the "messageAdded"
// event, broadcast for each new message. The assistant's message starts
// empty and fills in through Response events.
type Message struct {
	ID      int64  `json:"id"`
	Role    string `json:"role"`
	Content string `json:"content"`
}

func (Message) EventName() string { return "messageAdded" }

// SendMessageArgs is the argument of SendMessage.
type SendMessageArgs struct {
	Content string `json:"content"`
}

// Response is one streamed token of the assistant's reply. Content is the
// reply so far and the last event has Done set.
type Response struct {
	MessageID int64  `json:"messageId"`
	Delta     string `json:"delta"`
	Content   string `json:"content"`
	Done      bool   `json:"done"`
}

func (Response) EventName() string { return "response" }

// streamReply yields the model's reply to history one token at a time, with
// the system prompt first. The final yield carries the stream error, if any.
// The client reads OPENAI_API_KEY and OPENAI_BASE_URL from the environment
// on each call, like the OpenAI SDKs in every language.
func streamReply(ctx context.Context, history []Message) iter.Seq2[string, error] {
	return func(yield func(string, error) bool) {
		messages := []openai.ChatCompletionMessageParamUnion{openai.SystemMessage(systemPrompt)}
		for _, message := range history {
			if message.Role == "assistant" {
				messages = append(messages, openai.AssistantMessage(message.Content))
			} else {
				messages = append(messages, openai.UserMessage(message.Content))
			}
		}

		client := openai.NewClient()
		stream := client.Chat.Completions.NewStreaming(ctx, openai.ChatCompletionNewParams{
			Model:    model,
			Messages: messages,
		})
		defer stream.Close()
		for stream.Next() {
			chunk := stream.Current()
			if len(chunk.Choices) == 0 || chunk.Choices[0].Delta.Content == "" {
				continue
			}
			if !yield(chunk.Choices[0].Delta.Content, nil) {
				return
			}
		}
		if err := stream.Err(); err != nil {
			yield("", err)
		}
	}
}
