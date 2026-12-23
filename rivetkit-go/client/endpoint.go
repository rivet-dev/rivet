package client

import (
	"errors"
	"fmt"
	"net"
	"net/url"
	"os"
	"strings"
)

// parsedEndpoint is an endpoint with URL auth credentials split out and
// stripped. It mirrors `parse_endpoint_auth` in the Rust shared types and
// `tryParseEndpoint` in TypeScript, so a Go process resolves the same
// connection as the other runtimes.
type parsedEndpoint struct {
	endpoint  string
	namespace string
	token     string
}

// parseEndpointAuth parses an endpoint that may carry
// `https://namespace:token@host` URL auth. It rejects query strings,
// fragments, and a token without a namespace.
func parseEndpointAuth(endpoint string) (parsedEndpoint, error) {
	u, err := url.Parse(endpoint)
	if err != nil || u.Scheme == "" || u.Host == "" {
		return parsedEndpoint{}, fmt.Errorf("invalid URL: %s", endpoint)
	}
	if u.RawQuery != "" || u.ForceQuery {
		return parsedEndpoint{}, errors.New("endpoint cannot contain a query string")
	}
	if u.Fragment != "" {
		return parsedEndpoint{}, errors.New("endpoint cannot contain a fragment")
	}
	var out parsedEndpoint
	if u.User != nil {
		out.namespace = u.User.Username()
		out.token, _ = u.User.Password()
		if out.token != "" && out.namespace == "" {
			return parsedEndpoint{}, errors.New("endpoint cannot have a token without a namespace")
		}
		u.User = nil
	}
	out.endpoint = u.String()
	return out, nil
}

// isLocalEngineEndpoint reports whether the endpoint points at an engine on
// this machine. Local engines started by RivetKit use the `default` token,
// so the token falls back to it only when this is true.
func isLocalEngineEndpoint(endpoint string) bool {
	u, err := url.Parse(endpoint)
	if err != nil {
		return false
	}
	host := u.Hostname()
	if host == "" {
		return false
	}
	if strings.EqualFold(host, "localhost") {
		return true
	}
	ip := net.ParseIP(strings.Trim(host, "[]"))
	if ip == nil {
		return false
	}
	return ip.IsLoopback() || ip.IsUnspecified()
}

// resolvedConnection is the connection after URL auth, environment fallbacks
// and defaults are applied.
type resolvedConnection struct {
	endpoint  string
	token     string
	namespace string
	pool      string
}

// resolveConnection mirrors `transformClientConfig` in RivetKit for
// TypeScript and `resolve_connection` in the Rust client. Credentials in the
// endpoint URL win, then the explicit options, then `RIVET_TOKEN`,
// `RIVET_NAMESPACE` and `RIVET_POOL`; a credential given both in the URL and
// separately is an error rather than a silent override.
func resolveConnection(cfg *config) (resolvedConnection, error) {
	parsed, err := parseEndpointAuth(cfg.endpoint)
	if err != nil {
		return resolvedConnection{}, fmt.Errorf("invalid endpoint: %w", err)
	}
	configuredToken, tokenSet := cfg.token, cfg.tokenSet
	if !tokenSet {
		configuredToken, tokenSet = os.LookupEnv("RIVET_TOKEN")
	}
	configuredNamespace, namespaceSet := cfg.namespace, cfg.namespaceSet
	if !namespaceSet {
		configuredNamespace, namespaceSet = os.LookupEnv("RIVET_NAMESPACE")
	}
	if parsed.namespace != "" && namespaceSet {
		return resolvedConnection{}, errors.New("cannot specify namespace both in the endpoint URL and as a separate config option")
	}
	if parsed.token != "" && tokenSet {
		return resolvedConnection{}, errors.New("cannot specify token both in the endpoint URL and as a separate config option")
	}

	out := resolvedConnection{endpoint: parsed.endpoint}
	switch {
	case parsed.token != "":
		out.token = parsed.token
	case tokenSet:
		out.token = configuredToken
	case isLocalEngineEndpoint(parsed.endpoint):
		// Only an engine this machine runs gets the built-in `default` token.
		out.token = "default"
	}
	switch {
	case parsed.namespace != "":
		out.namespace = parsed.namespace
	case namespaceSet:
		out.namespace = configuredNamespace
	default:
		out.namespace = "default"
	}
	out.pool = cfg.pool
	if out.pool == "" {
		out.pool = os.Getenv("RIVET_POOL")
	}
	if out.pool == "" {
		out.pool = "default"
	}
	return out, nil
}
