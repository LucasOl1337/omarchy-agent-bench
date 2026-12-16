#!/usr/bin/env bash
# Install omarchy-agent-bench v2 (Rust single multicall binary + QML Station widget).
# Safe to run on PC (Station 8/9, 3 monitors) or Notebook (lightweight mode).
set -euo pipefail

root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
bin_src="${AGENT_BENCH_BIN:-$root/rust/target/release/agent-bench}"
station=""
enable_services=1
install_plugin=1

usage() {
  cat <<'EOF'
Install omarchy-agent-bench v2 (Rust + QML bar widget).

Usage: ./install.sh [options]
  --bin PATH       Prebuilt agent-bench release binary (default: rust/target/release/agent-bench)
  --station N      Configure Station mode (e.g. --station 8 or --station 9 for 3 monitors)
  --no-enable      Copy files only; do not enable/restart systemd user units
  --no-plugin      Skip installing lol.benches QML bar widget
  -h, --help       Show this help
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --bin) bin_src="$2"; shift 2 ;;
    --station) station="$2"; shift 2 ;;
    --no-enable) enable_services=0; shift ;;
    --no-plugin) install_plugin=0; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "unknown option: $1" >&2; usage; exit 1 ;;
  esac
done

# Default binary: always let cargo rebuild it (a no-op when up to date), so a stale
# target/release from an older checkout is never installed over fresh sources.
if [[ "$bin_src" == "$root/rust/target/release/agent-bench" || ! -x "$bin_src" ]]; then
  echo "Building release binary with cargo..."
  (cd "$root/rust" && cargo build --release)
  bin_src="$root/rust/target/release/agent-bench"
fi

# Resolve real $HOME so symlinks like /home/lol -> /home/lho never break installation.
real_home="$(readlink -f "$HOME")"
bindir="$real_home/.local/bin"
cfgdir="$real_home/.config/agent-bench"
sysdir="$real_home/.config/systemd/user"
mkdir -p "$bindir" "$cfgdir" "$sysdir/agent-bench@.service.d" "$sysdir/app-agent\\x2dbench.slice.d"
chmod 700 "$cfgdir"
rm -rf "$sysdir/agent-bench-views.service.d"

# Atomic binary install + multicall symlinks
install -m 0755 "$bin_src" "$bindir/agent-bench.new"
mv -f "$bindir/agent-bench.new" "$bindir/agent-bench"
for alias in agent-bench-web agent-bench-mcp fila-promotor; do
  ln -sf "$bindir/agent-bench" "$bindir/$alias"
done

# Openbox config
openbox_src="$root/contrib/openbox/openbox.xml"
[[ -f "$openbox_src" ]] || openbox_src="$root/legacy/desktop/openbox.xml"
if [[ -f "$openbox_src" && ! -f "$cfgdir/openbox.xml" ]]; then
  sed "s|@PREFIX@|$real_home/.agents|g" "$openbox_src" > "$cfgdir/openbox.xml"
fi

# Station config.toml if requested and not yet present
if [[ -n "$station" && ! -f "$cfgdir/config.toml" ]]; then
  cat > "$cfgdir/config.toml" <<EOF
# omarchy-agent-bench v2 — Station dedicada nos monitores
station = $station
geometry = "1600x1000"
remote_resize = false
idle_seconds = 900
heavy_slots = 2
vram_min_free_mib = 9000
cpu_quota_normal = "300%"
EOF
  chmod 600 "$cfgdir/config.toml"
fi

# Systemd user units pointing to the Rust binary
cat > "$sysdir/agent-bench@.service" <<EOF
[Unit]
Description=Agent Bench v2 (%i)

[Service]
Type=simple
ExecStart=$bindir/agent-bench _boot %i
ExecStop=$bindir/agent-bench _close-browser %i
KillMode=control-group
TimeoutStopSec=15
Restart=on-failure
RestartSec=2
UMask=0077
MemoryAccounting=yes
MemoryHigh=4G
MemoryMax=6G
CPUWeight=50
TasksMax=4096

[Install]
WantedBy=default.target
EOF

# Persistent SSH tunnel to the CDP of a bench hosted on another machine ([remote_benches]).
cat > "$sysdir/agent-bench-tunnel@.service" <<EOF
[Unit]
Description=Agent Bench v2 SSH tunnel to remote bench %i
After=network-online.target
StartLimitIntervalSec=0

[Service]
Type=simple
ExecStart=$bindir/agent-bench _tunnel %i
Restart=always
RestartSec=5
UMask=0077
EOF

cat > "$sysdir/agent-bench-views.service" <<EOF
[Unit]
Description=Agent Bench v2 event-driven views supervisor (Station/Hyprland)
After=graphical-session.target
PartOf=graphical-session.target

[Service]
Type=notify
ExecStart=$bindir/agent-bench views
TimeoutStartSec=15
KillMode=control-group
Restart=on-failure
RestartSec=3
UMask=0077

[Install]
WantedBy=graphical-session.target
EOF

cat > "$sysdir/agent-bench@.service.d/10-cota.conf" <<'EOF'
# Fora da fila pesada a bancada usa até 3 núcleos (removido em runtime pela fila).
[Service]
CPUQuota=300%
EOF

cat > "$sysdir/app-agent\\x2dbench.slice.d/prioridade.conf" <<'EOF'
[Slice]
CPUWeight=30
IOWeight=30
CPUQuota=800%
EOF

# Install native Omarchy/Station QML bar widget
if [[ "$install_plugin" -eq 1 && -d "$root/contrib/omarchy/plugin/lol.benches" ]]; then
  pdir="$real_home/.config/omarchy/plugins/lol.benches"
  mkdir -p "$pdir"
  # Copy only changed files: touching the plugin makes the Omarchy shell reload its plugins
  # (Station included) even when nothing changed.
  changed=0
  for f in "$root/contrib/omarchy/plugin/lol.benches/"*; do
    if ! cmp -s "$f" "$pdir/$(basename "$f")"; then
      cp -f "$f" "$pdir/"
      changed=1
    fi
  done
  if [[ "$changed" -eq 1 ]]; then
    echo "Installed QML bar widget to $pdir"
  else
    echo "QML bar widget already up to date in $pdir"
  fi
fi

if [[ "$enable_services" -eq 1 ]]; then
  systemctl --user daemon-reload
  systemctl --user enable agent-bench-views.service
  systemctl --user restart agent-bench-views.service
  echo "Enabled and restarted agent-bench-views.service (Rust v2 event-driven supervisor)."
fi

echo "Installed agent-bench v2 to $bindir/agent-bench"
"$bindir/agent-bench" versao || true
