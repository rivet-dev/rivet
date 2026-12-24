#!/bin/sh
# Runs every test with in-memory services: no Engine, no network, no API key.
set -eu
cd "$(dirname "$0")"
exec blood test rivet examples e2e --release "$@"
