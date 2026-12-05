# Notiq

A Dynamic Island for Windows. A small native notch at the top of your screen that follows your AI coding agents, your music and your messages.

Notiq is a single native executable written in Rust (Slint UI, Win32). It uses about 25 MB of RAM and almost no CPU when idle.

## Build

Requires Rust (stable, `x86_64-pc-windows-gnu` or `-msvc`).

```
cargo build --release
```

The app is `target\release\notiq.exe`. Settings and data live in `%APPDATA%\Notiq`.

## Test

```
cargo test --workspace
```
