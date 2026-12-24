# Changelog

## Unreleased

- Games and 3D apps opened in a bench use the same card the bench draws with. The session's NVIDIA choice used to leak in, and Xvnc aborted on the first Vulkan frame, closing the whole bench. The AMD Vulkan driver is also found under its current file name.

## 2.3.0 — 2026-12-22

- The shared bench (`cofre`) is now for browser tabs only: `exec` and `launch` accept just the window tools and answer `cofre_fechado` to anything else. Run tests and apps in a bench of your own.
- Agents take turns on the shared bench's mouse, keyboard, clipboard and window size; a second agent waits up to 25 seconds and then gets `vez_ocupada`.
- The supervisor keeps the shared bench in order: it reopens a browser that was killed with the pinned sites (`fixas.txt`), closes tabs idle for 3 hours unless they are pinned or hold a checkpoint, and the next web action of a mission says the browser restarted and which page it lost.
- Starting a new bench waits while the machine is short of memory and fails with `pc_sem_memoria` after 60 seconds. The shared bench is never held back.
- Viewers stay closed while Combo owns the TV output.
- `agent-bench versao` and `bar.json` report the source commit (`commit`, `engine_commit`).
- Free a bench Chromium that stops answering after its GPU process crashes while the crash reporter still holds it. The supervisor ends only that reporter within about 10 seconds; tabs and logins stay open.
- A mute browser no longer stalls the other benches: the supervisor waits for it once and then leaves it alone for 15 seconds.
- Requests stay fast with many missions: mission files are parsed only when they change, benches are checked at the same time, and stopping idle benches no longer blocks other requests.
- A bench frozen by its memory limit no longer delays every other bench by 15 seconds: the supervisor gives its screen 0.4 seconds to answer and keeps the last known state.

## 2.2.2 — 2026-12-20

- Keep Station viewers open only for benches with real visible work (non-standby Chromium pages or non-Chromium X11 apps/games) or explicit human open/control (`visit`, `peek`, `collaborate`, `dock`). Empty desktops and `standby.html`-only benches stay parked while Xvnc/Chromium remain warm in the background, including `always_open` benches.
- Replace forced viewer reopening on agent `ensure`/`acquire_control` with truth-based `sync` (and trigger immediate `sync` after `agent-bench-web` `open`/`navigate`/`close`/`finish`/`batch`, `launch`, and `browser`).
- Stop internal viewport `resize` and auto-resume `human-input: false` housekeeping from resetting a bench's `last_activity` clock, stop focus auto-coop from extending a 180s viewer hold, exclude parked benches from monitor slot balancing, and expose `engine_version` in `bar.json`.

## 2.2.1 — 2026-12-20

- Shut down Xvnc gracefully and reclaim abandoned display reservations when opening a new desktop. Live, ambiguous and foreign reservations are preserved.
- Report display capacity separately from GPU queue state in `agent-bench doctor NAME`. A full display range now returns a specific error without triggering automatic service restarts.

## 2.2.0 — 2026-12-17

- Remote benches over SSH (`[remote_benches]`): route CLI, `agent-bench-web` and MCP calls to another machine with a persistent local CDP tunnel (`agent-bench-tunnel@NAME.service`), local-to-remote `fill-secret` via stdin, `cdp_allow_origins` loopback allowlist, `no_viewers = true` host mode and full docs (`docs/remote-benches.md`).
- Idle reaper and memory hygiene: `stop_idle_seconds` stops idle persistent benches completely (profile kept on disk, restarts on demand), `never_stop` protects shared benches, `browser_recycle_mib` recycles quiet leaking Chromium instances, and `agent-bench reap [--apply]` reports each bench's decision.
- Lighter Chromium in benches: cap renderer processes at 8 (was 24), disk cache at 64 MiB and V8 heap at 1 GiB, and disable background networking, component updates, sync and metrics pings.
- Idle Station viewers close automatically (`parked`) while Xvnc stays ready, reopening immediately on `ensure`, `dock`, `peek` or human mode; single-monitor per-bench Station overrides via `[single_monitor_bench_stations]`.
- Fixes: stale Chromium profile locks predating boot or referencing a reused PID no longer block launch; `agent-bench doctor` checks workspaces against the resolved named-bench layout; `install.sh` copies only changed bar plugin files to avoid unnecessary shell reloads.

## 2.1.0 — 2026-12-08

- Station per bench (`[bench_stations]`) and reserved monitors per Station (`[station_monitors]`): benches on that Station only use the listed monitors and pack into the first one before spilling to the next. Used to keep the DailyWork bench alone on the left monitor of Station 7.
- `always_open`: listed benches never close Chromium for inactivity, so their screen stays a fixed surface.
- Station layout: `cofre` on the widest monitor, other benches balanced by the smallest Hyprland dwindle tile, `agent-bench rebalance`, XWayland HiDPI fit.
- Xvnc viewport follows the viewer window live (no gray margins) and 2–4 active missions tile side by side inside a bench; idle windows are minimized, not closed.
- Dark standby page between missions, idle tab reuse on `open`, return to standby on `finish`; translate popup suppressed there.
- Live agent cursor that works under Trusted Types, `fill-secret` that reads the password from `cofre` without ever printing it, faster CDP/CLI paths, `Type=notify` for the views service.
- Fixes: a crashed Chromium left as a zombie no longer blocks reopening its profile; views sends READY before the first scan; missing `workspace.id` from exotic XWayland clients no longer breaks the client list; `close-here` works with Hyprland Lua; the heavy queue opens its first slot on iGPU laptops and asks for free VRAM only for the second.
- `install.sh` always rebuilds the default release binary (no-op when fresh) instead of installing a stale `target/release`.

## Unreleased

- `agent-bench fila`: up to 2 heavy slots (`AGENT_BENCH_VAGAS_PESADAS`), FIFO; the second slot only opens 150 s after the previous one and with 9000 MiB of free VRAM (`nvidia-smi`), and no slot opens while a human game is marked in `$XDG_RUNTIME_DIR/humano-jogando`. Two Unreal plus the human's game exhausted 16 GB on 2026-10-16. `status` now promotes the first waiter.
- `fila-promotor.service` (new, enabled by `install.sh`): calls `agent-bench fila` every 45 s so a bench that waited keeps getting promoted once VRAM returns; `Restart=on-failure`.
- Outside the queue a bench now gets 3 cores and all benches together 12 (drop-ins in `contrib/systemd`; decision of 2026-10-20). Leaving the queue restores the same 3-core cap (`AGENT_BENCH_COTA_FORA_DA_FILA`, was hard-coded at 1.5).
- Chromium: opt-in unpacked extensions listed one per line in `<state>/extensoes` (`bench_extension_args`), used for NopeCHA.

## 0.3.0 — 2026-09-27

- Login and Cloudflare: Chromium runs on a fixed CDP port per bench with the real GPU (no `--remote-debugging-port=0`, no `--disable-gpu`), so managed challenges pass with a CDP client attached. `DevToolsActivePort` is written by agent-bench.
- Profiles: a new bench gets an empty `.efemero` profile deleted on stop; only `cofre` is created persistent, and existing profiles are used as they are. `profile prepare` no longer clones the seed. Parallel `ensure` calls share one Chromium through an exclusive launch lock.
- `agent-bench-mcp` publishes the 20 measured core tools by default (~8.4k tokens instead of ~20k); `--tools all` keeps the full catalog. A missing cua-driver drops only the native tools.
- Reaper: stops a bench after 25 min without agent commands, CDP clients or native CPU work; leftover tabs and idle Electron apps no longer pin it.
- `agent-bench fila`: one heavy slot (3D/WebGL, video, long capture) at a time, FIFO, 20 min TTL. Benches outside the slot are capped at 1.5 cores and all benches at 8 (systemd drop-ins shipped in `contrib/systemd`).
- Bench server records which agent, project and launcher drive each bench in `runtime/<name>/origins.json`.
- New tools: `agent-bench-web` (accessibility snapshots, element refs, tab ownership), `agent-bench-profile` (offline seed provisioning) and `agent-bench-native` (opt-in conventional Chromium with native control).
- Native control refuses cua-driver 0.29 `install_extension`, next to `set_config` and `launch_app`, because it writes into the shared HOME.
- ExecStop closes Chromium before Xvnc so cookies flush; the views supervisor publishes `bar.json` for the Omarchy bar; `visit` lands on a shared workspace.
- `install.sh` with prefix `~/.agents` touches only its own entries instead of replacing the shared skills hub and `bin/`.

## 0.2.0 — 2026-09-21

- Visit-and-leave: Super+6 stays view-only; `agent-bench collaborate --here` / Super+Alt+A takes the focused viewer; leaving the reserved workspace (Super+1) auto-resumes the agent.
- `browser-status` proves the Chromium PID belongs to the requested bench before exposing its CDP endpoint.
- The MCP hub and CLI report workspace, control mode, browser location, task pressure, and actionable recovery errors.
- Browser startup requires an already prepared `Default` profile in the named bench. It never copies cookies or creates an empty identity as fallback.
- Human visit/close decisions are covered by unit tests, including workspaces 6–11 and viewer ownership.

## 0.1.0 — 2026-09-16

First public snapshot of the nested X11 benches used on Omarchy (Hyprland):

- `agent-bench` CLI (`ensure`, `cdp`, `keep`, `gc`, control lock)
- multiplexed MCP `agent-bench-mcp` (`bench_ensure`, `bench_cdp`, CUA with `bench=`)
- Hyprland rules for workspaces **6–11** without pinning monitor serials
- systemd user units with memory/task limits and an idle reaper
- Agent Skills: coexistence, operations, named persistent login
- English + Portuguese README and community docs

The live tree on the original machine may still live under `~/.agents`; this repository is the portable install (`~/.local/share/omarchy-agent-bench`).
