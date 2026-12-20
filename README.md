# Screen Capture

A Windows service, written in Rust, that captures a whole screen or a selected area on
any monitor and saves it as a PNG.

## Use

Press **Ctrl+Alt+Shift+S**. The screens freeze and dim.

| Action | Result |
| --- | --- |
| Drag | Capture that area (it may span monitors) |
| Click | Capture the whole monitor under the pointer |
| Esc, right-click, or the hotkey again | Cancel |

The capture opens in a preview window. **Save as PNG...** (Enter or Ctrl+S) saves it;
**Close** (Esc) discards it. Closing the window does not stop the service.

## Requirements

- 64-bit Windows 11, or Windows 10 version 1703 or later (tested on Windows 11)
- Administrator rights to install, upgrade or uninstall
- To build: Rust 1.85 or later with the MSVC toolchain, and Visual Studio Build Tools with
  the **Desktop development with C++** workload

## Build and install

Build in an ordinary terminal:

```powershell
cargo build --release
```

To try it without installing, run `.\target\release\screen-capture.exe agent`. Press
Ctrl+C to quit before installing.

To install, open a terminal with **Run as administrator** and run:

```powershell
.\target\release\screen-capture.exe install
```

This copies the program to `C:\Program Files\ScreenCapture` and starts the service, which
also starts with Windows.

**Upgrade:** save any open captures, build the new version and run `install` again. If an
upgrade fails, the previous version is restored.

**Uninstall:** run `.\target\release\screen-capture.exe uninstall` as administrator.

### Using it on another PC

The default build needs the Microsoft Visual C++ Redistributable (x64). To build an
executable that needs nothing beyond Windows itself:

```powershell
$env:RUSTFLAGS = "-C target-feature=+crt-static"
cargo build --release
Remove-Item Env:RUSTFLAGS
```

The program is not code-signed, so SmartScreen or security policy may block it.

## How it works

Windows isolates services from the desktop, so one executable plays two roles. The
**service** runs as LocalSystem without a UI and keeps an **agent** running in each active
user session. The agent runs as the signed-in user and owns the hotkey and windows.

| File | Responsibility |
| --- | --- |
| `src/main.rs` | Command line and shared constants |
| `src/install.rs` | Install, upgrade with rollback, uninstall |
| `src/service.rs` | Service lifecycle and agent supervision |
| `src/agent.rs` | Hotkey and message loop |
| `src/overlay.rs` | Choosing a monitor or an area |
| `src/preview.rs` | Preview window and save dialog |
| `src/bitmap.rs` | Screen snapshot, cropping, PNG encoding |
| `src/util.rs` | Small Win32 helpers |

To change the hotkey, edit the `RegisterHotKey` call in `src/agent.rs` and the displayed
text, `HOTKEY_TEXT`, in `src/main.rs`. Then build and install again.

## Troubleshooting

Start with `C:\Program Files\ScreenCapture\service.log`. It says if another program already
uses the hotkey.

The hotkey does not work on the lock screen or on administrator (UAC) prompts, and
protected video may appear black in captures.

## Development

```powershell
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --all -- --check
```

## License

[MIT](LICENSE)
