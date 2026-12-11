# Rexc

A Ghostty-style Linux client (GTK4 + libadwaita) for remote
[Rex](https://www.superlogical.com/rex/docs/what-is-rex) servers. Work in progress.
Rexc is an independent project, not made by or affiliated with Superlogical.

## Build

Everything needed to build (Zig, Rust, GTK4 and libadwaita headers) lives in the
Docker image from `Dockerfile`, based on Ubuntu 24.04; the host needs Docker and
make. `make` runs each step in a container with the repository mounted, and the
outputs land in `target/` as with plain cargo. Binaries run on the host, which
only needs glibc 2.39, GTK 4.14, and libadwaita 1.5 or newer.

```sh
git submodule update --init --depth 1
make             # first run builds the image and libghostty-vt (~8 min)
make test
make clippy
target/release/rexc --help
```

`make appimage` packages Rexc as `target/appimage/Rexc-<version>-<commit>-x86_64.AppImage`,
with GTK4 and libadwaita inside. It needs glibc 2.39 or newer (Ubuntu 24.04,
Debian 13, Fedora 40, or later) and takes fonts, X11, and Wayland from the system.

`make shell` opens a shell in the build container, and `make run CMD='...'`
runs one command there. Rust's version is pinned in `rust-toolchain.toml`,
which the image installs. Without Docker, `scripts/build-ghostty-vt.sh` and
`cargo build` work on a host that has the same tools.

## Use

Set the host running the Rex server in `~/.config/rexc/config` (or
`$XDG_CONFIG_HOME/rexc/config`), as any SSH destination: a `~/.ssh/config`
host alias, `user@host`, or `ssh://user@host:port`. This file is the only
place it is set.

```
host = build-box
```

```sh
rexc                             # open a window on the first session (or a new one)
rexc open work                   # open a window on session "work"
rexc ls | new -l work | kill work | capture work
```

The title in the header drops down a list of every session; pick one to show
it, or delete one with its trash button (after a confirmation). Rex windows
are tabs and Rex blocks are splits:

| Keys | Action |
| --- | --- |
| Ctrl+Shift+N | New session |
| Ctrl+Shift+K | Switch session |
| Ctrl+Shift+T | New tab |
| Ctrl+Shift+R | Rename the tab |
| Ctrl+Shift+O / Ctrl+Shift+E | Split right / down |
| Ctrl+Shift+W | Close pane |
| Ctrl+Alt+Arrows, Ctrl+Shift+[ / ] | Move between panes |
| Ctrl+PageUp / PageDown, Alt+1..9 | Switch tabs |
| Ctrl+Shift+Enter | Zoom the pane |
| Ctrl+Shift+C / Ctrl+Shift+V | Copy / paste |
| Shift+PageUp / PageDown | Scroll back |
| Ctrl+= / Ctrl+- / Ctrl+0 | Font size: larger / smaller / reset |

Until you name a tab, it shows the title its program set, or else the
program running in it, such as `claude` or `zsh`, as in Rex for iOS. Tabs can
also be clicked, closed, dragged into a new order, and renamed from their
right-click menu.

The mouse works as in Ghostty: drag to select (double click for a word, triple
for a line, Alt for a rectangle), which also fills the primary selection;
middle click pastes it. When a program asks for the mouse, clicks and the wheel
go to it instead, and Shift selects. Programs that copy their own selection
with OSC 52, such as Claude Code, put it on the clipboard. The wheel scrolls
back through history.

If the connection drops, the window stays open and reconnects to the same
session. If the session shown is destroyed, the window moves to another.

Keys go to the server as key events (`client.key`), so Rex's own Lua key
bindings apply. Input methods work through GTK. The font is the system's
monospace font at 12 pt; Ctrl+= and Ctrl+- change its size for the window.

SSH uses key or agent authentication (BatchMode). `rex` is looked for on the
remote non-interactive PATH, in `~/.local/bin`, `/opt/homebrew/bin`,
`/usr/local/bin`, and inside Rex.app.
Set `REXC_LOG=debug` for logs.

## Layout

- `crates/ghostty-vt`: bindgen bindings and a small safe wrapper for libghostty-vt,
  plus a scanner that finds where a snapshot ends in a stream.
- `crates/rex-proto`: the Rex protocol: SSH transport, control and data WebSockets,
  and the `rex1` APC message splitter.
- `crates/rexc`: the client: `gui/` is the GTK window, `pane.rs` keeps one
  terminal per visible block in sync, `layout.rs` turns split trees into cells.
- `Makefile`, `Dockerfile`: the build, run in the Docker image.
- `scripts/`: the libghostty-vt and AppImage builds, key code generation,
  `capture-stream.py` (which captures `testdata/`), and `gui-smoke/`, which
  drives the window headless against a real server.
- `packaging/`: the desktop entry and icon.
- `testdata/`: terminal streams captured from a real server.

The protocol reference is served by every Rex server at `GET /llms.txt`.

## License

MIT; see `LICENSE`. libghostty-vt, built from the `third_party/ghostty`
submodule, is MIT licensed by the Ghostty authors.
