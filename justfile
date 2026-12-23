[group('release')]
release *ARGS:
	pnpm --filter=publish release {{ ARGS }}

[group('release')]
preview-publish REF:
	gh workflow run .github/workflows/publish.yaml --ref "{{ REF }}"

[group('docker')]
docker-build:
	docker build -f docker/engine/Dockerfile --target engine-full -t rivetdev/engine:local .

[group('docker')]
docker-run:
	docker compose -f self-host/control-plane/docker-compose/docker-compose.yml up -d --wait

[group('docker')]
docker-stop:
	docker compose -f self-host/control-plane/docker-compose/docker-compose.yml stop

[group('skill-evals')]
object-store-regenerate *args:
	python3 vendor/object_store/regenerate.py "$@"

# Regenerate the committed SlateDB source from its pinned release and patch series.
[group('dependencies')]
[positional-arguments]
slatedb-regenerate *args:
	python3 vendor/slatedb/regenerate.py "$@"

# Fail if the committed SlateDB source differs from its patch series.
[group('dependencies')]
[positional-arguments]
slatedb-check *args:
	python3 vendor/slatedb/regenerate.py --check "$@"

# Fail if a BARE schema version that an OSS release shipped has changed.
[group('schemas')]
schemas-check-released:
	python3 scripts/schemas/released_schemas.py

# Re-pin released schema versions after a release. Needs the OSS release tags fetched locally.
[group('schemas')]
schemas-pin-released:
	python3 scripts/schemas/released_schemas.py --update

# Build the RivetKit C ABI library (`target/<profile>/librivetkit_ffi.{so,a}`).
[group('rivetkit-ffi')]
ffi-build *ARGS:
	cargo build -p rivetkit-ffi {{ ARGS }}

# Regenerate the committed C header from the crate source.
[group('rivetkit-ffi')]
ffi-header:
	cbindgen --config rivetkit-rust/packages/rivetkit-ffi/cbindgen.toml --crate rivetkit-ffi --output rivetkit-rust/packages/rivetkit-ffi/include/rivetkit.h
	cp rivetkit-rust/packages/rivetkit-ffi/include/rivetkit.h rivetkit-go/internal/ffi/include/rivetkit.h

# Fail if the committed C header is out of date with the crate source.
[group('rivetkit-ffi')]
ffi-header-check:
	cbindgen --config rivetkit-rust/packages/rivetkit-ffi/cbindgen.toml --crate rivetkit-ffi --output /tmp/rivetkit-ffi-header-check.h
	diff -u rivetkit-rust/packages/rivetkit-ffi/include/rivetkit.h /tmp/rivetkit-ffi-header-check.h
	diff -u rivetkit-rust/packages/rivetkit-ffi/include/rivetkit.h rivetkit-go/internal/ffi/include/rivetkit.h

# Build the C counter example against the debug library.
[group('rivetkit-ffi')]
ffi-example: ffi-build
	cc -std=c11 -Wall -Wextra -Werror -I rivetkit-rust/packages/rivetkit-ffi/include rivetkit-rust/packages/rivetkit-ffi/examples/counter.c -L target/debug -lrivetkit_ffi -lpthread -ldl -lm -o target/debug/rk-counter-example
	@echo "run with: LD_LIBRARY_PATH=target/debug target/debug/rk-counter-example"
