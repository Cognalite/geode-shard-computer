# Geode Computer Use Shard

High-efficiency Windows desktop control Native Shard for [Geode](https://github.com/Cognalite/Geode) (`id: computer`, `platforms: [windows]`, `@geode/shard-sdk >=3.7.0`, `@geode/ui >=2.9.0`).

## Architecture

- **`helper/`** — Persistent native Rust Windows helper (`geode-computer-host.exe`):
  - Per-Monitor DPI Awareness V2 (`SetProcessDpiAwarenessContext` + embedded application manifest)
  - Warm DXGI Desktop Duplication (`IDXGIOutputDuplication`) with automatic GDI `BitBlt` fallback, block-luma frame hashing, native resize + JPEG encoding, subtle synthetic cursor dot, last-click ring, and opt-in `annotate: true` boxes
  - Dedicated MTA COM thread running bounded single-shot `IUIAutomationCacheRequest` walks scoped to the active window
  - Hardware-faithful `SendInput` (`MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`, scan-codes, clipboard-preserving `Ctrl+V` fast-paste, guaranteed held-key/button release on abort)
  - Native Win32 layered border glow + non-activating floating top-center Stop pill marked `WDA_EXCLUDEFROMCAPTURE` + session-scoped `WH_KEYBOARD_LL` global stop hotkey listener (`LLKHF_INJECTED` filtered)
- **`server/`** — Lean Bun + TypeScript Shard server exposing `computer_observe`, `computer_act`, exclusive `computer` `1.0.0` role, pinned SHA-256 binary resolver + local Cargo dev fallback, structural AX differ, guarded 16-step batch executor, adaptive settle, control-session lifecycle, and Settings HTTP routes.
- **`ui/`** — Single auto-saving Settings section (`Shards → Computer Use → Settings`) built on `@geode/ui` `2.9.0` with zero new Geode workspace tabs, pages, or widgets.

## Development & Verification

Build & test the Rust Windows helper:

```powershell
cd helper
cargo test -- --nocapture
cargo clippy --all-targets -- -D warnings
cargo build --release
```

Run the full Shard feature suite against a built Geode checkout:

```powershell
$env:GEODE_CHECKOUT = "C:\path\to\Geode\geode"
bun run test
```

Run Geode's static & UI layout verifier:

```powershell
bun "$env:GEODE_CHECKOUT\dist\sdk\check.js" .
```

## License

Apache-2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
