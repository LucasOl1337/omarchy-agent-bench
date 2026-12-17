# Auditoria da versão v2.2.0

Data: 2026-12-17

## Base e candidato

- Último GitHub Release oficial: `v2.1.0` (`2bb14c2`, 08/12/2026), igual a `origin/main` antes do release e ancestral direto da `main` local.
- `main` local antes do bump: `7d04f64` (9 commits à frente de `origin/main`).
- Candidato final: `7d04f64` + commit de release `v2.2.0` (`rust/Cargo.toml`, `rust/Cargo.lock`, `CHANGELOG.md`, `artifacts/releases/v2.2.0/`).
- Branches remotas não mescladas e excluídas deste release:
  - `origin/fix/station-viewer-idle` (`ee22107`) e `origin/fix/doctor-layout-1212` (`dd05c24`): equivalentes já integrados em `main` como `094d262` e `ebe89c1`.
  - `origin/ronda-noturna-20261210/oab-hardening-perf` (`1c53ffb`) e `origin/estacao-sem-hyprland` (`96a02d7`): frentes paralelas antigas fora do candidato `main`; preservadas intactas no remoto.

## Matriz de mudanças

| Mudança | Comportamento anterior → atual | Commits / arquivos | Agente / sessão (confiança) | Situação | Destino |
| --- | --- | --- | --- | --- | --- |
| Station própria com 1 monitor | Override de Station só considerava layout multi-monitor → `[single_monitor_bench_stations]` aplica override específico com 1 tela | `357ea56` (`config.rs`, `views.rs`, `tests.rs`, `README*`) | Codex `rollout-2026-12-12T09-16-58` / Claude `8ca07510` (média) | integrada | Novidades |
| Lock antigo após boot/reuso de PID | `SingletonLock` apontando para PID reutilizado bloqueava abertura → detecta lock anterior ao boot e PID de outro binário | `b591e26` (`bench.rs`) | Codex `rollout-2026-12-12T09-20-45` / Claude `8ca07510` (média) | integrada | Correções |
| `doctor` com layout da bancada | `doctor` comparava contra Station padrão e gerava falso erro → resolve override da bancada nomeada | `ebe89c1` (`bench.rs`, `tests.rs`) | Codex `rollout-2026-12-12T09-55-20` / Claude `4bce296f` (média) | integrada | Correções |
| Fechar viewer ocioso na Station | Bancadas sem missão mantinham janelas `vncviewer` no alternador → fecha viewer (`parked`) e reabre sob demanda | `094d262` (`views.rs`) | Claude Fable 5.2 (`Co-Authored-By`, sessão `8ca07510`, alta) | integrada | Melhorias |
| Parada completa e reciclagem de RAM | Reaper só fechava Chromium após 15 min e não tratava leak → `stop_idle_seconds`, `never_stop`, `browser_recycle_mib`, `agent-bench reap` e cópia incremental do plugin no `install.sh` | `7b1951f` (`bench.rs`, `config.rs`, `main.rs`, `views.rs`, `install.sh`, `tests.rs`) | Agente não identificado (somente Git `LucasOl`, 16/12) | integrada | Novidades + Sistemas |
| Bancadas remotas via SSH + túnel CDP | Bancadas só rodavam localmente → `[remote_benches]`, `agent-bench-tunnel@.service`, `cdp_allow_origins`, `no_viewers = true`, `fill-secret --secret-stdin`, docs completas | `d799a1b`, `8f5745e`, `187b3dc` (`remote.rs`, `bench.rs`, `config.rs`, `main.rs`, `views.rs`, `web/mod.rs`, `install.sh`, `docs/remote-benches.md`, `tests.rs`) | Agente não identificado (somente Git `LucasOl`, 16/12) | integrada | Novidades + Sistemas |
| Chromium mais econômico nas bancadas | Chromium subia com 24 renderers, cache/heap sem teto e serviços de fundo → `--renderer-process-limit=8`, `--disk-cache-size=67108864`, `--js-flags=--max-old-space-size=1024`, sem background networking/sync/updater | `7d04f64` (`bench.rs`, `tests.rs`) | Antigravity (`a6ed9168-93c5-43b8-bbc1-876f35801491`, alta) | integrada | Melhorias |

## Cobertura de sessões

- **Claude** (`~/.claude/projects`): encontrado (sessões de 12/12 correlacionadas a `094d262`, `ebe89c1`, `357ea56`, `b591e26`).
- **Codex** (`~/.codex/sessions`, `~/.codex/archived_sessions`): encontrado (sessões de 12/12 correlacionadas a `357ea56`, `b591e26`, `ebe89c1`).
- **Antigravity** (`~/.gemini/antigravity-cli/brain`): encontrado (sessão atual `a6ed9168-93c5-43b8-bbc1-876f35801491`, autora de `7d04f64` e deste release).
- **Hermes** (`~/.hermes/sessions`, `~/.hermes/state`): nenhuma sessão relacionada encontrada nas fontes consultadas.
- **Grok** (`~/.grok`): nenhuma sessão relacionada encontrada nas fontes consultadas.
- **Pi** (`~/.pi/agent/sessions`): nenhuma sessão relacionada encontrada nas fontes consultadas.
- **Orca**: fonte indisponível (`~/.orca` e `~/.local/share/orca` ausentes).
- **Lacuna registrada:** os commits de 16/12 (`7b1951f`, `d799a1b`, `8f5745e`, `187b3dc`) não tiveram correspondência direta nos históricos locais consultados e foram sustentados pelo diff e testes em Git.

## Validações

- `cargo test --release`: 29 aprovados, 0 falhas.
- `cargo build --release`: ok.
- `cargo clippy --all-targets`: 14 avisos preexistentes (mesmo conjunto da `v2.1.0`), 0 erros e 0 avisos novos.
- `bash -n install.sh`: ok.
- Deploy local / produção: `./install.sh --no-plugin` recompilou e instalou `v2.2.0` em `~/.local/bin/agent-bench` e reiniciou `agent-bench-views.service`.

## Não aplicável

- **Migrations:** não existem neste projeto.
- **Deploy em nuvem:** ferramenta desktop/local; o ambiente de produção é o binário instalado em `~/.local/bin/agent-bench` + `agent-bench-views.service` no PC `lol`.

## Pendências e riscos residuais

- As novas flags econômicas do Chromium só entram em vigor em cada bancada quando seu navegador é reaberto ou reciclado.
- `[remote_benches]` segue comentado no `~/.config/agent-bench/config.toml` local enquanto `pc-isa` estiver offline.
- Os 14 avisos antigos de `cargo clippy` permanecem fora do escopo deste release.
