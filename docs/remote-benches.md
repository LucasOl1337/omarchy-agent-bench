# Remote benches (bench hosted on another PC)

A bench listed in `[remote_benches]` lives on another machine that runs agent-bench too.
Consumers on this machine keep calling the same commands with the same name:

```toml
# ~/.config/agent-bench/config.toml (consumer side, e.g. PC lol)
[remote_benches]
napassarela-temu = "pc-isa"   # SSH host from ~/.ssh/config
```

- `ensure`, `start`, `cdp`, `browser`, `browser-status`, `stop`, `status`, `doctor`, `exec`,
  `launch`, `clipboard`, `screenshot`, `agent-bench-web` and the MCP `bench_*` tools run on the
  host over SSH (`ssh -F ~/.ssh/config`, BatchMode).
- The remote Chromium CDP is exposed locally by `agent-bench-tunnel@NAME.service`
  (`ssh -N -L 127.0.0.1:29100+ → 127.0.0.1:REMOTE`, ExitOnForwardFailure, ServerAlive 15 s,
  Restart=always). It is also the SSH master reused by every other call for that bench.
  State: `~/.local/state/agent-bench/remote/NAME.json` (host, local and remote port).
- `cdp` returns `browser_url`, `port` and `webSocketDebuggerUrl` on the local port; the remote
  PID only appears as `remote_pid`.
- `fill-secret` reads `cofre` on the consumer side and passes the secret to the host engine on
  SSH stdin (`--secret-stdin`), never in argv or logs. `screenshot` and `upload` copy files.
- `AGENT_BENCH_LOCAL=1` bypasses the routing (diagnostics, rollback).
- Profiles and cookies never move between machines: log in on the host bench (si-fazer-login).

Host side (`~/.config/agent-bench/config.toml` on the PC that hosts benches):

```toml
no_viewers = true                     # no bench windows on this user's screen
always_open = ["napassarela-temu"]    # 15-min timers: keep Chromium open between runs
# Chromium rejects CDP WebSockets whose Origin is not its own port: list the tunnel ports.
cdp_allow_origins = ["http://127.0.0.1:29100", "http://127.0.0.1:29101"]
```

Enable linger for the host user (`loginctl enable-linger`) so benches survive logout.

## Limits

- Playwright `download.save_as` and `set_input_files(path)` act on the host's disk when the
  browser is remote. Consumers that download or upload files (Amazon reports/inventory) need
  in-page fetch / file payloads before moving to a remote bench.
- Clipboard needs `xclip` on the host.

## Rollback

Remove the `[remote_benches]` line, `systemctl --user stop agent-bench-tunnel@NAME`, and
`agent-bench ensure NAME` starts the local bench again with its untouched profile.
