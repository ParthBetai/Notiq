# Notiq

A Dynamic Island for Windows. A small native notch at the top of your screen that follows your AI coding agents, your music and your messages, with Nova, a hovering visor drone, living inside it.

Notiq is a single native executable written in Rust (Slint UI, Win32). No Electron, no browser engine, no background services. It sleeps between frames when nothing moves and gives its memory back to Windows when it is idle.

## What it does

- **Follows your coding agents live.** Claude Code, Codex and Antigravity: working, waiting for an answer, done, failed, which tool is running, how much of the limit is used. One click in Settings → AI installs the hooks; Notiq only touches its own entries and backs up the file first.
- **Your editor.** A small VS Code / Antigravity extension lets Nova see the file you are in and apply edits you approve.
- **Talk to Nova.** General questions go to Claude Code, Codex, or your own ChatGPT, Claude or Gemini API key (Settings → AI). Keys are encrypted with Windows DPAPI and never written to logs.
- **Message popups.** New WhatsApp, Instagram, email and (optionally) other chat messages pop up in the notch. Notiq reads the Windows notification list, so Windows notifications must be on. Message text is never saved.
- **Welcome back.** When you unlock your PC, Nova greets you by name with a different line each time.
- **Music.** Spotify now playing and controls; Nova dances to the real audio level.
- **Focus timer, clipboard history, file tray, quick note, weather, calendar, battery and volume.**
- **Mirror.** A quick camera check before a call. Frames are only shown, never saved.
- **Word check.** Finds typos and grammar slips in the open Word document and fixes the ones you accept.
- **Home screen.** Pick which quick apps sit on the island's home page.

Everything stays on your PC. The only network calls are the ones you turn on (weather, calendar, Spotify, your AI provider).

Windows does not let apps draw on the lock screen, so Notiq appears once you are signed in.

## Build

Requires Rust (stable, `x86_64-pc-windows-gnu` or `-msvc`). On the GNU toolchain `windres` (part of MinGW binutils) embeds the icon and version info; without it (or on MSVC) the build still works, just without the icon.

```
cargo build --release
```

The app is `target\release\notiq.exe`. Settings and data live in `%APPDATA%\Notiq`.

The editor extension is prebuilt in `assets\notiq-editor.vsix`; rebuild it with `extension\build-vsix.ps1`.

## Test

```
cargo test --workspace
```

## Shortcuts

- `Ctrl + Alt + T` opens the island (and brings it back if it got lost).
- `Ctrl + Alt + 1 … 6` jumps to Home, Music, Claude, Focus, Clipboard, Note.
