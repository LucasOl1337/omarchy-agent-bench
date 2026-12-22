# omarchy-agent-bench (v2 — Rust)

**Dê aos agentes de IA o próprio desktop X11 isolado no [Omarchy](https://omarchy.org) / Hyprland + Station — sem nunca roubar seu mouse, seu foco nem sua GPU dedicada.**

[English](README.md) · [Legado v1 (Python)](legacy/README.md) · [Docs](docs/)

## O que mudou na v2 (Rust)

A v2 substitui a pilha Python v1 por um **binário único multicall em Rust** (`~5,4 MiB`, zero dependência dinâmica de OpenSSL/`libseccomp`) + um **widget nativo QML/JS** (`lol.benches`) para a barra do Omarchy / `yakumy.station`.

| Métrica | Legado v1 (Python) | v2 (Rust) | Ganho |
| --- | --- | --- | --- |
| CPU ociosa do `agent-bench-views` (janela 5 s) | `53,0 ms` | **`0,08 ms`** | **~662× menor** |
| RAM do `agent-bench-views` | `34,9 MiB` | **`2,48 MiB`** | **14× menor** |
| Startup CLI (`--help` / `profiles`) | `114–215 ms` | **`1,3–1,6 ms`** | **70–134× mais rápido** |
| `ensure` (quente) / `cdp` (quente) | ~180–200 ms | **`1,9 ms` / `3,1 ms`** | **~65–95× mais rápido** |
| `agent-bench-web observe` | ~260 ms | **`4–21 ms`** | **12–65× mais rápido** |
| `agent-bench-mcp` (init + 23 tools + chamada) | >1.200 ms | **`33,6 ms`** | **>35× mais rápido** |
| Uso da RTX 4070 pelas bancadas | 0 | **0 (100% iGPU)** | Isolada |

### Destaques

- **Station dedicada nos 3 monitores (`yakumy.station` + Hyprland Lua IPC)**: o `cofre` fica automaticamente no monitor ultrawide central e as demais bancadas se distribuem nos laterais (priorizando maior área no desempate). O supervisor abre as janelas no workspace reservado, sem pedir foco inicial. Enquanto o Combo usa a TV, as bancadas destinadas à mesma saída continuam rodando sem abrir janelas automaticamente. Para ver uma delas, use `agent-bench visit NOME`. Ao sair do Combo, a exibição automática volta na próxima verificação.
- **Viewport adaptativo (zero espaço cinza) + Auto-tiling lado a lado**: o supervisor `views` ajusta o `Xvnc` ao vivo via RandR (`VNC-0`) para o tamanho exato da janela no Hyprland (ex.: `2732×1110` no ultrawide, `2028×1110` no 2K, `1516×822` no FHD, com piso seguro de `960×640`). Quando 2–4 missões trabalham ao mesmo tempo na mesma bancada (como o `cofre`), o runtime organiza as janelas Chromium ativas **lado a lado sem sobreposição** via CDP `Browser.setWindowBounds`, minimiza janelas ociosas antigas sem fechar abas, dispensa `Page.bringToFront` sobre a outra janela e volta para 100% da tela assim que só 1 missão fica ativa (`agent-bench tile` / `agent-bench resize`).
- **Cursor visual ao vivo do agente + modo Coop**: o `agent-bench-web` desenha uma seta colorida estilo multiplayer (construída 100% com `createElementNS`, zero `innerHTML` — funciona até em sites com Trusted Types CSP como Google/Gmail) com o **nome/origem do agente, missão e ação** + onda no ponto clicado + selo de modo (`Agente` / `Coop` / `Pausado`), totalmente `pointer-events: none` e ocultado em screenshots. Focar uma bancada ativa `coop` na hora (seu mouse funciona junto com o agente); `Super+Alt+A` pausa/retoma (`humano` ↔ `coop`).
- **Web turbinada (`agent-bench-web`)**: `auto-wait`, clique e preenchimento fundidos em 1 ida CDP (promove `StaticText` para o `parentElement` clicável + hit-test de 5 pontos), `batch` multi-passo reutilizando a mesma sessão CDP anexada, `fill-secret` sem vazamento (lê a senha do `cofre` em memória após validar origem HTTPS exata e `input[type=password]`, sem nunca imprimir ou logar o valor), Set-of-Marks (`screenshot --marks` + `click --mark N`), iframes/OOPIFs (`frames`), checkpoints `keep-tab` preservados em restart do Chromium (`browser_restarted: true`) e proteção `sent_here`/`repeat_send`.
- **Catálogo de perfis reutilizáveis**: `cofre` como padrão compartilhado + perfis dedicados salvos sob demanda (`agent-bench profile-save NOME "descrição" --tag ...`) + limpeza automática de perfis descartáveis (`.efemero`) no `stop`.
- **MCP + CUA + Seccomp + Fila pesada de GPU**: `agent-bench-mcp` multiplexa `bench_*` e `cua-driver` com `NativeGuard` (PID/cgroup v2) e filtro BPF seccomp nativo em Rust bloqueando `UI_DEV_CREATE` (`EPERM`); `agent-bench fila` protege jogos humanos (`/run/user/UID/humano-jogando`) e VRAM livre.

### Station por bancada e monitor reservado

Em `~/.config/agent-bench/config.toml`:

```toml
station = 9                              # Station padrão das bancadas
always_open = ["dailywork-campanhas"]    # Chromium dessas bancadas nunca fecha por ociosidade

[bench_stations]
dailywork-campanhas = 7                  # esta bancada vive na Station 7

[single_monitor_bench_stations]
dailywork-campanhas = 8                  # só quando o mapa da Station tem uma saída
dailywork-navegacao = 8

[station_monitors]
7 = ["HDMI-A-1"]                         # na Station 7, bancadas só usam estes monitores, nesta ordem
```

Com `[station_monitors]`, as bancadas daquela Station ocupam só os monitores listados e enchem o primeiro antes de passar ao próximo (só transbordam quando a menor janela ficaria abaixo de 960×640). O resto da Station fica livre para apps e terminais. Mudou o arquivo: `systemctl --user restart agent-bench-views.service`.

## A bancada compartilhada (`cofre`)

Um navegador logado atende todos os agentes, então lá cada um usa só a própria aba.

- `exec` e `launch` aceitam apenas ferramentas de janela (`xdotool`, `xprop`, `wmctrl`, `xclip`, `xrandr`, `xwininfo`, `import`). Testes, scripts e outros navegadores vão em bancada própria.
- O que mexe na tela inteira (clique por posição, tamanho, área de transferência) pede a vez, que vence 20 s depois da última ação. As abas do `agent-bench-web` seguem em paralelo.
- Abas de uma missão parada há 3 h são fechadas, menos as com pendência registrada e as de sites fixos.
- Os sites de `sessions/cofre/fixas.txt` (um endereço por linha) voltam depois que o navegador reinicia, e o `agent-bench-web` avisa cada missão do que ela perdeu.
- Uma bancada nova espera, e depois é recusada, enquanto o PC estiver sem memória.

`AGENT_BENCH_COMPARTILHADAS` lista as bancadas compartilhadas (padrão `cofre`).

## Estrutura do repositório

```text
rust/                                # Binário único multicall v2 (agent-bench, agent-bench-web, agent-bench-mcp, fila-promotor)
contrib/omarchy/plugin/lol.benches/  # Widget nativo QML para a barra do Omarchy / Station
contrib/openbox/openbox.xml          # Configuração mínima do Openbox dentro do Xvnc
install.sh                           # Instalador v2 (compila, instala atômico, systemd, widget QML)
legacy/                              # Implementação anterior v1 em Python preservada
```

## Instalação rápida

```bash
# PC com 3 monitores e Station dedicada (ex.: Station 9):
./install.sh --station 9

# Notebook ou workspaces clássicos:
./install.sh

# Conferir saúde, GPU integrada e layout:
agent-bench doctor
agent-bench versao
```
