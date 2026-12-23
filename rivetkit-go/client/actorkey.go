package client

import "strings"

// Actor keys have one canonical encoding, shared by every runtime: parts
// joined with `,`, an empty part written as `\0`, and `\` and `,` inside a
// part escaped with `\`. The actor REST API still speaks the older slash
// form. Both encoders here are twins of `rivetkit_shared_types::actor_key`
// and run the same vectors in tests.

// canonicalKey encodes parts in the canonical form.
func canonicalKey(parts []string) string {
	return joinKey(parts, ',')
}

// gatewayQueryKey is the `rvt-key` value a client sends for parts: the
// canonical key, or empty for the empty key, whose parameter is omitted.
func gatewayQueryKey(parts []string) (string, bool) {
	if len(parts) == 0 {
		return "", false
	}
	return canonicalKey(parts), true
}

// slashKey encodes parts in the slash form the actor REST API takes: parts
// joined with `/`, the empty key as `/`, an empty part as `\0`, and `\` and
// `/` inside a part escaped.
func slashKey(parts []string) string {
	if len(parts) == 0 {
		return "/"
	}
	return joinKey(parts, '/')
}

func joinKey(parts []string, separator rune) string {
	var b strings.Builder
	for i, part := range parts {
		if i > 0 {
			b.WriteRune(separator)
		}
		if part == "" {
			b.WriteString(`\0`)
			continue
		}
		for _, r := range part {
			if r == '\\' || r == separator {
				b.WriteRune('\\')
			}
			b.WriteRune(r)
		}
	}
	return b.String()
}
