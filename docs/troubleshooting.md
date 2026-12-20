# Troubleshooting

## No free display for a bench

Run `agent-bench doctor NAME` on the host. Check `running` before retrying. For a stopped bench, `display_slots.free` counts unused displays and `display_slots.reclaimable` counts abandoned reservations. The report is read-only. Opening a new desktop with `agent-bench ensure NAME` automatically recovers verified stale slots.

If both counts are zero, keep the same bench name and wait for a slot to open. Avoid repeated starts, manual deletion of X sockets or locks, and stopping other missions. For GPU waits check `fila_waiting` and `agent-bench fila status` separately. Once a disposable bench you created has no pending work, release it with `agent-bench stop NAME`.

## Viewer gone, desktop still alive

`agent-bench list` shows `display: :8N` and `viewer_pid: null`. Apps keep running.

This is expected when a bench is idle (empty desktop or Chromium sitting only on its standby page): the Station viewer parks automatically so unused blue windows do not crowd the workspace, and reopens as soon as a real page or GUI app appears. To open a parked bench manually:

```sh
agent-bench visit NAME   # or: agent-bench dock NAME / agent-bench peek NAME
```

If a bench with active work still has no viewer, inspect the supervisor:

```sh
journalctl --user -u agent-bench-views.service -e
systemctl --user start agent-bench-views.service
agent-bench dock NAME
```

Crash / signal exits reschedule a reopen. A clean viewer close stays closed until active work appears or the user opens it explicitly.

## `Acompanhamento indisponível`

The views socket is down. Start `agent-bench-views.service`. New input commands refuse to run against the human session instead of “helpfully” clicking there.

## Human took control

Error: *O humano assumiu esta bancada.* Wait for **Give back to agent**. Do not `agent-bench resume` unless asked.

## CDP `fechado` or `endpoint sem conexão`

```sh
agent-bench browser NAME
agent-bench cdp NAME
```

Invalid `DevToolsActivePort` is treated as disconnected. The code does **not** fall back to a browser on `$DISPLAY` of the human session.

## Workspace 12 appeared on my monitor

A custom script allocated outside 6–11, or Hyprland created a workspace because something focused it. Stop that. This project’s allocator never picks 12+. Move the stray window away; do not `hyprctl dispatch workspace 12` from an agent.

## `hyprctl dispatch workspace` moved *me*

That command switches the workspace of the focused monitor. Agents must not use it. The supervisor places the viewer silently (`no_initial_focus`, suppress activate).

## Limits / OOM

Each bench is a systemd user service with `MemoryMax=6G`. Chromium is the usual consumer. `stop` the bench you own; do not kill another unit.

## Logs

```sh
journalctl --user -u agent-bench@NAME.service -e
# session log:
less ~/.local/share/omarchy-agent-bench/desktop/sessions/NAME/session.log
```

If you installed elsewhere, the sessions directory is `$PREFIX/desktop/sessions`.

## MCP has no tools

The harness is not launching `agent-bench-mcp`. `cua-driver status` without a global daemon is normal: this MCP does not use the human CUA daemon. Probe `bench_doctor` or CUA `get_screen_size` with `bench` set.

More cases: [`desktop/USAGE.md`](../desktop/USAGE.md).
