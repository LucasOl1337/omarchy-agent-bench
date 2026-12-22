# omarchy-agent-bench (v2 — Rust)

**Give AI agents their own isolated X11 desktops on [Omarchy](https://omarchy.org) / Hyprland + Station — without ever touching your mouse, focus, or discrete GPU.**

[Português](README.pt-BR.md) · [Legacy Python v1](legacy/README.md) · [Docs](docs/)

## What's new in v2 (Rust)

`omarchy-agent-bench` v2 replaces the multi-script Python v1 stack with a **single multicall Rust binary** (`~5.4 MiB`, zero OpenSSL / `libseccomp` dynamic deps) plus a **native QML/JS Omarchy/Station bar widget** (`lol.benches`).

| Metric | Legacy v1 (Python) | v2 (Rust) | Gain |
| --- | --- | --- | --- |
| `agent-bench-views` idle CPU (5s window) | `53.0 ms` | **`0.08 ms`** | **~662× less** |
| `agent-bench-views` RAM | `34.9 MiB` | **`2.48 MiB`** | **14× less** |
| CLI startup (`--help` / `profiles`) | `114–215 ms` | **`1.3–1.6 ms`** | **70–134× faster** |
| `ensure` (warm) / `cdp` (warm) | ~180–200 ms | **`1.9 ms` / `3.1 ms`** | **~65–95× faster** |
| `agent-bench-web observe` | ~260 ms | **`4–21 ms`** | **12–65× faster** |
| `agent-bench-mcp` (init + 23 tools + call) | >1,200 ms | **`33.6 ms`** | **>35× faster** |
| Discrete GPU (RTX 4070) usage by benches | 0 | **0 (100% iGPU)** | Isolated |

### Highlights

- **Dedicated Multi-Monitor Station (`yakumy.station` + Hyprland Lua IPC)**: runs natively on a dedicated Station (e.g. Station 8 or 9 across 3 monitors). `cofre` automatically binds to the center ultrawide monitor while other benches balance across lateral monitors (preferring larger monitor area on ties). The supervisor opens viewers on their assigned workspaces without requesting initial focus. While Combo uses the TV, benches assigned to that output keep running without automatically opening viewers. Use `agent-bench visit NAME` to view one explicitly. Automatic viewers resume on the next scan after Combo exits.
- **Adaptive Zero-Gray Viewport + Side-by-Side Mission Auto-Tiling**: `views` live-resizes each bench's `Xvnc` via RandR (`VNC-0`) to match its real Hyprland viewer size (e.g. `2732×1110` on ultrawide, `2028×1110` on QHD, `1516×822` on FHD, clamped to a safe `960×640` floor). Whenever 2–4 missions are active simultaneously inside a shared bench (like `cofre`), `agent-bench-web` tiles their Chromium windows **side-by-side with zero overlap** via CDP `Browser.setWindowBounds`, minimizes idle background windows without closing tabs, skips overlapping `Page.bringToFront`, and expands back to 100% when down to 1 active mission (`agent-bench tile` / `agent-bench resize`).
- **Live Multiplayer Agent Cursor + Coop Mode**: `agent-bench-web` renders a non-intrusive (`pointer-events: none`, Trusted-Types-safe `createElementNS` — zero `innerHTML`) colored cursor arrow + agent origin/mission pill + click ripple + mode badge directly in Chromium, auto-hiding during screenshots. Focusing a viewer automatically enables `coop` (your physical mouse works alongside the agent); `Super+Alt+A` toggles `coop` ↔ `humano` (paused).
- **Turbocharged `agent-bench-web`**: auto-wait, fused single-round-trip SPA smart-click & smart-fill (promotes `StaticText` nodes to clickable parents + 5-point hit-test), `batch` multi-step execution reusing one attached CDP target session, zero-leak `fill-secret` (reads passwords directly from `cofre` in memory after verifying exact HTTPS origin and `input[type=password]`, never logging or echoing the secret), Set-of-Marks (`screenshot --marks` + `click --mark N`), OOPIF iframe discovery (`frames`), resilient 24h `keep-tab` checkpoints across Chromium restarts (`browser_restarted: true`), and `sent_here`/`repeat_send` anti-resubmit protection.
- **Reusable Named Profiles (`profiles`, `profile-save`, `profile-rm`)**: keep `cofre` as the shared vault, save reusable dedicated profiles on demand (e.g. `cofre-dr-gustavo`, `cofre-yt-x`), and auto-clean disposable `.efemero` profiles on `stop`.
- **Multiplexed MCP + CUA + Seccomp + Heavy GPU Queue**: `agent-bench-mcp` integrates `cua-driver` with PID/cgroup v2 `NativeGuard` and a pure-Rust Linux x86_64 BPF seccomp filter blocking `ioctl(..., UI_DEV_CREATE)` (`EPERM`); `agent-bench fila` manages heavy 3D/video jobs with `CPUQuota`, VRAM checks, and `/run/user/UID/humano-jogando` game protection.

### Per-bench Station and reserved monitor

In `~/.config/agent-bench/config.toml`:

```toml
station = 9                              # default Station for benches
always_open = ["dailywork-campanhas"]    # these benches never close Chromium for inactivity

[bench_stations]
dailywork-campanhas = 7                  # this bench lives on Station 7

[single_monitor_bench_stations]
dailywork-campanhas = 8                  # only when the Station map has one output
dailywork-navegacao = 8

[station_monitors]
7 = ["HDMI-A-1"]                         # on Station 7, benches only use these monitors, in order
```

With `[station_monitors]`, benches on that Station use only the listed monitors and fill the first before moving to the next (spilling only when the smallest tile would drop below 960×640). The rest of the Station stays free for apps and terminals. After editing: `systemctl --user restart agent-bench-views.service`.

## The shared bench (`cofre`)

One logged-in browser serves every agent, so agents only use their own tab there.

- `exec` and `launch` accept window tools only (`xdotool`, `xprop`, `wmctrl`, `xclip`, `xrandr`, `xwininfo`, `import`). Tests, scripts and other browsers need a bench of their own.
- Actions on the whole screen (clicks by position, resizing, clipboard) take a turn that lapses 20 s after the holder's last action. Tabs driven by `agent-bench-web` run in parallel.
- Tabs of a mission quiet for 3 h are closed, unless they have a checkpoint or sit on a pinned site.
- Sites in `sessions/cofre/fixas.txt` (one URL per line) come back after a browser restart, and `agent-bench-web` tells each mission which tabs it lost.
- A new bench waits, then is refused, while the PC is out of memory.

`AGENT_BENCH_COMPARTILHADAS` lists the shared benches (default `cofre`).

## Repository layout

```text
rust/                                # Rust v2 single multicall binary (agent-bench, agent-bench-web, agent-bench-mcp, fila-promotor)
contrib/omarchy/plugin/lol.benches/  # Native Quickshell/Omarchy bar widget
contrib/openbox/openbox.xml          # Minimal Openbox config for nested Xvnc sessions
install.sh                           # v2 installer (builds if needed, atomic install, systemd units, QML widget)
legacy/                              # Archived Python v1 implementation
```

## Quick install

```bash
# Build and install v2 on a 3-monitor Station setup (e.g. Station 9):
./install.sh --station 9

# Or on a single-screen laptop / classic workspaces:
./install.sh

# Verify health, GPU isolation, and Station layout:
agent-bench doctor
agent-bench versao
```

### Recommended Hyprland bindings (`~/.config/hypr/bindings.lua`)

```lua
o.bind("SUPER + ALT + B", "Bancadas dos agentes", "~/.local/bin/agent-bench visit")
o.bind("SUPER + ALT + A", "Bancada: alternar Coop/Pausa", "~/.local/bin/agent-bench toggle-control --here")
o.bind("SUPER + ALT + P", "Bancada: espiar/devolver cofre", "~/.local/bin/agent-bench peek cofre")
```

## Everyday commands

```bash
# Reusable profiles
agent-bench profile-save cofre-projeto "Descrição curta" --tag projeto
agent-bench profiles --query projeto

# Semantic web control
agent-bench-web open --bench cofre --mission m1 --url https://example.com
agent-bench-web observe --bench cofre --mission m1
agent-bench-web screenshot --bench cofre --mission m1 --marks
agent-bench-web click --bench cofre --mission m1 --mark 3
agent-bench-web fill-secret --bench cofre --mission m1 --vault-item "My App · prod" --origin app.example.com
agent-bench-web batch --bench cofre --mission m1 --steps-json '[...]'
agent-bench-web finish --bench cofre --mission m1

# Heavy GPU/3D queue
agent-bench fila status
agent-bench fila render-job rodar -- ./render.sh
```
