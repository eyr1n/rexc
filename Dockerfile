# Build environment for rexc. Everything needed to build lives here: Zig
# (for libghostty-vt), Rust, and the GTK4/libadwaita development files.
#
# The base is Ubuntu 24.04 LTS, the oldest common desktop with GTK 4.14 and
# libadwaita 1.5, which rexc needs. Binaries built here, and the AppImage
# with its bundled libraries, need glibc 2.39 or newer, so they run on it
# and anything newer (Debian 13, Fedora 40, ...).
FROM ubuntu:24.04

RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      build-essential ca-certificates curl git pkg-config python3 xz-utils \
      clang libclang-dev \
      libgtk-4-dev libadwaita-1-dev \
 && rm -rf /var/lib/apt/lists/*

# Zig, checked against the sha256 that ziglang.org publishes for it. Keep in
# step with minimum_zig_version in third_party/ghostty/build.zig.zon.
ARG ZIG_VERSION=0.17.0
RUN set -eu; \
    arch="$(uname -m)"; case "$arch" in aarch64|arm64) arch=aarch64 ;; esac; \
    curl -fsSL https://ziglang.org/download/index.json -o /tmp/index.json; \
    set -- $(python3 -I -c 'import json,sys; d=json.load(open("/tmp/index.json"))[sys.argv[1]][sys.argv[2]+"-linux"]; print(d["tarball"], d["shasum"])' "$ZIG_VERSION" "$arch"); \
    curl -fsSL "$1" -o /tmp/zig.tar.xz; \
    echo "$2  /tmp/zig.tar.xz" | sha256sum -c -; \
    mkdir -p /opt/zig; tar -xJf /tmp/zig.tar.xz -C /opt/zig --strip-components=1; \
    ln -s /opt/zig/zig /usr/local/bin/zig; rm /tmp/zig.tar.xz /tmp/index.json; \
    zig version

# Build as the host user so files written into the mounted repo stay theirs.
ARG UID=1000
ARG GID=1000
# The image's own `ubuntu` user holds 1000; make way for the host's IDs.
RUN userdel -r ubuntu 2>/dev/null || true; \
    groupadd -g "$GID" dev && useradd -m -u "$UID" -g "$GID" -s /bin/bash dev
USER dev
ENV RUSTUP_HOME=/home/dev/.rustup \
    CARGO_HOME=/home/dev/.cargo \
    PATH=/home/dev/.cargo/bin:$PATH

# Rust as rust-toolchain.toml pins it, so the image and the repository
# can't disagree.
COPY rust-toolchain.toml /tmp/toolchain/
RUN curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs \
      | sh -s -- -y --profile minimal --default-toolchain none \
 && cd /tmp/toolchain && rustup toolchain install && rustc --version

# The repository is mounted from the host, owned by whoever cloned it.
RUN git config --global --add safe.directory '*'

# Mount points for the caches, created here so named volumes start out
# owned by the dev user.
RUN mkdir -p /home/dev/.cargo/registry /home/dev/.cargo/git /home/dev/.cache/zig

WORKDIR /work

# Headless GUI testing: a virtual X server, input and screenshot tools, and
# fonts with CJK and emoji coverage. Last, so the toolchain layers above stay
# cached when this changes.
USER root
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      xvfb xauth xdotool imagemagick \
      fonts-dejavu-core fonts-noto-cjk fonts-noto-color-emoji \
 && rm -rf /var/lib/apt/lists/*
USER dev

# AppImage packaging: linuxdeploy (which carries appimagetool) and its GTK
# plugin, pinned and checked by sha256. In a container there is no FUSE, so
# AppImages extract themselves to run. librsvg2-common is the SVG image
# loader the plugin bundles: icons GTK doesn't carry itself, such as
# tab-new-symbolic, come from the system theme as SVG.
USER root
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      file desktop-file-utils libglib2.0-bin libgdk-pixbuf2.0-bin librsvg2-bin librsvg2-common \
 && rm -rf /var/lib/apt/lists/*
ARG LINUXDEPLOY_VERSION=1-alpha-20251107-1
ARG LINUXDEPLOY_SHA256=c20cd71e3a4e3b80c3483cef793cda3f4e990aca14014d23c544ca3ce1270b4d
ARG LINUXDEPLOY_GTK_COMMIT=7a3fbc31a9e5075073ff8790f26effbac5f84453
ARG LINUXDEPLOY_GTK_SHA256=b0f4cbc684a0103a9651f0955b635eaea0096b3a66c0f5a2c2aa337960375171
RUN set -eu; mkdir -p /opt/linuxdeploy; cd /opt/linuxdeploy; \
    curl -fsSL -o linuxdeploy-x86_64.AppImage \
      "https://github.com/linuxdeploy/linuxdeploy/releases/download/$LINUXDEPLOY_VERSION/linuxdeploy-x86_64.AppImage"; \
    echo "$LINUXDEPLOY_SHA256  linuxdeploy-x86_64.AppImage" | sha256sum -c -; \
    curl -fsSL -o linuxdeploy-plugin-gtk.sh \
      "https://raw.githubusercontent.com/linuxdeploy/linuxdeploy-plugin-gtk/$LINUXDEPLOY_GTK_COMMIT/linuxdeploy-plugin-gtk.sh"; \
    echo "$LINUXDEPLOY_GTK_SHA256  linuxdeploy-plugin-gtk.sh" | sha256sum -c -; \
    chmod +x linuxdeploy-x86_64.AppImage linuxdeploy-plugin-gtk.sh; \
    ln -s /opt/linuxdeploy/linuxdeploy-x86_64.AppImage /usr/local/bin/linuxdeploy; \
    ln -s /opt/linuxdeploy/linuxdeploy-plugin-gtk.sh /usr/local/bin/linuxdeploy-plugin-gtk.sh
ENV APPIMAGE_EXTRACT_AND_RUN=1
USER dev
