# Everything builds inside the Docker image from ./Dockerfile; the host only
# needs Docker and make. Outputs land in target/, as with plain cargo:
#
#   make                build target/release/rexc
#   make test           run the tests
#   make clippy         lint
#   make appimage       package target/appimage/Rexc-<version>-<commit>-x86_64.AppImage
#   make shell          open a shell in the build container
#   make run CMD='...'  run a command in the build container
#   make image          (re)build the Docker image
#
# DOCKER_ARGS adds arguments to `docker run`, such as extra mounts.

IMAGE ?= rexc-dev
DOCKER_ARGS ?=
TTY := $(shell test -t 0 && echo -t)
GHOSTTY_VT := third_party/ghostty-vt-out/lib/libghostty-vt.a

# Cargo's registry and Zig's cache live in named volumes so they survive
# between runs; target/ is the repository's own.
DOCKER_RUN = docker run --rm -i $(TTY) \
	-v "$(CURDIR):/work" \
	-v rexc-cargo-registry:/home/dev/.cargo/registry \
	-v rexc-cargo-git:/home/dev/.cargo/git \
	-v rexc-zig-cache:/home/dev/.cache/zig \
	$(DOCKER_ARGS) $(IMAGE)

.PHONY: all build test clippy appimage shell run image ensure-image

all: build

image:
	docker build --build-arg UID="$$(id -u)" --build-arg GID="$$(id -g)" -t $(IMAGE) .

ensure-image:
	@docker image inspect $(IMAGE) >/dev/null 2>&1 || $(MAKE) image

# libghostty-vt from the pinned submodule (~8 min the first time).
$(GHOSTTY_VT): | ensure-image
	$(DOCKER_RUN) scripts/build-ghostty-vt.sh

build: $(GHOSTTY_VT)
	$(DOCKER_RUN) cargo build --release --workspace
	@echo "built: target/release/rexc" >&2

test: $(GHOSTTY_VT)
	$(DOCKER_RUN) cargo test --workspace

clippy: $(GHOSTTY_VT)
	$(DOCKER_RUN) cargo clippy --workspace --all-targets

appimage: build
	$(DOCKER_RUN) scripts/build-appimage.sh

shell: ensure-image
	$(DOCKER_RUN) bash

run: ensure-image
	$(DOCKER_RUN) sh -c '$(CMD)'
