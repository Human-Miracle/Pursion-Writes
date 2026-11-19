# Pursion Writes

A native macOS Markdown writing app written in Rust, with an AppKit editor.
Requires macOS 13 or later.

## Building

Install Rust with [rustup](https://rustup.rs), then run from the repository root:

```sh
source "$HOME/.cargo/env"       # if cargo is not already on PATH
cargo run -p pursion-writes     # development build
scripts/bundle.sh               # release build packaged as an app bundle
```

`scripts/bundle.sh` builds the release binary and writes
`target/bundle/Pursion Writes.app`, with `Info.plist`, the bundled fonts
under `Contents/Resources/`, and an ad-hoc code signature. Open it with
`open "target/bundle/Pursion Writes.app"`. The bundle is not notarised, so
it is for local use only.
