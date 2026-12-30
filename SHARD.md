---
format: 3
name: Computer Use
description: High-efficiency Windows desktop control with paired vision + cached UI Automation, unified 0..1000 coordinates, capture-excluded Stop indicator, and guarded batching.
version: 1.0.0
platforms:
  - windows
provides:
  - role: computer
    version: 1.0.0
    mode: exclusive
category: Desktop & OS
capabilities:
  - Paired Vision + UIA
  - Unified 0..1000 Coords
  - Capture-Excluded Stop Pill
  - Guarded Multi-Step Batching
examples:
  - Open Windows Settings, switch to dark mode, and confirm the change
  - Find the open Notepad window, paste my summary, and save it to Desktop
  - Resize my terminal and design app side by side on my primary monitor
images:
  - path: assets/preview-settings.png
    alt: Computer Use Shard Settings pane inside Geode's Shard popup with Stop hotkey, Allowed monitor, Auto-minimize Geode toggle, and verified Windows helper status
    caption: Stop hotkey, Allowed monitor & verified Windows helper settings
---
# Computer Use

Geode’s Native **Computer Use** Shard gives your chosen model fast, accurate, direct control over Windows desktop applications and OS settings — with zero local VLM/OCR/Python bloat and zero extra Geode UI chrome.

## How it works

- **Warm native Rust Windows helper (`geode-computer-host.exe`):** Runs Per-Monitor DPI Awareness V2, persistent DXGI Desktop Duplication (with automatic GDI fallback), a dedicated MTA COM UI Automation worker with single-shot cached tree walks, and hardware-faithful `SendInput` (scan-codes + clipboard-preserving fast-paste for long/multi-line text).
- **Always-paired vision + active-window UIA in unified `0..1000` coordinates:** `computer_observe` captures the full active/allowed monitor (`<=1280px` JPEG, `transientImages: true`, subtle synthetic cursor dot, opt-in `annotate: true` badges) paired with compact active-window UIA refs (`e1`, `e2`, …) projected into the exact same `0..1000` coordinate space, plus visible window bounds.
- **Guarded batching, adaptive settle & post-action diffs:** `computer_act` runs a single action or an ordered batch of up to 16 steps (`click`, `dblclick`, `right_click`, `middle_click`, `move`, `drag`, `scroll`, `type`, `key`, `focus_window`, `window_op`, `open_app`, `wait`, `assert`), halting immediately on stale refs, occlusion, elevated Administrator windows, Geode window self-exclusion, out-of-monitor targets, or user Stop — then settles adaptively and returns a compact AX diff + frame-hash-deduped screenshot.
- **Capture-excluded control indicator & anytime soft-stop:** While Geode is controlling your screen, a subtle monitor border glow and a slim non-activating floating top-center pill (`"Geode is controlling your screen · [Stop] (Esc×2)"`) stay visible to you and completely invisible to AI screenshots (`WDA_EXCLUDEFROMCAPTURE`). Clicking **Stop** or pressing your global stop hotkey aborts actions in `<5 ms`, releases held keys, restores Geode if auto-minimized, and stops further desktop control cleanly without killing the chat.

## Settings

Configure **Computer Use** under **Shards → Computer Use → Settings**:

- **Stop hotkey:** `Double-tap Esc` (default), `Ctrl+Alt+Backspace`, `Ctrl+Alt+S`, or `Pause` (active only while Geode is controlling the screen).
- **Allowed monitor:** `All monitors` (default) or a single connected Windows display.
- **Auto-minimize Geode:** Optionally minimize Geode’s window while controlling the desktop and restore it when finished (off by default).
- **Windows helper:** Shows binary status, version, verification source (`Prebuilt (SHA-256 verified)` or `Local Cargo build`), and one-click **Download / Repair** or **Rebuild** controls.

## Tools & Role

Strictly two tools — `computer_observe` (`readOnly: true`) and `computer_act` (`readOnly: false`) — automatically available in both **Chat Mode** and **Code Mode** via Geode’s SDK `3.7.0` host tools gateway. Also provides the exclusive `computer` `1.0.0` role (`status`, `observe`, `act`, `stop`). When the **Browser** Shard is installed, web browsing stays steered to `browser_*`.

See [README.md](README.md) for development and verification commands.
