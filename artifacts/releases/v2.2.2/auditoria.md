# Auditoria da versão v2.2.2

20 de dezembro de 2026 · Horários de Brasília

## Alcance

- **Produto:** `omarchy-agent-bench`. Base oficial `v2.2.1`, `08f9f68c65fcf50c5eef04d8f5a3078ce761efbb`, igual a `HEAD` e `origin/main` no inventário inicial, sem divergência. Um único checkout em `main`. O candidato de código `bf07e026d4f099fe459939a4d379219e8835b069` descende diretamente da base. A tag `v2.2.2` acrescenta apenas os artefatos de release (`artifacts/releases/v2.2.2/*`).
- **Satélites:** nenhum outro repositório precisou de alteração. O binário instalado em `~/.local/bin/agent-bench` e a unidade já existente `agent-bench-views.service` foram atualizados fora do Git; o widget QML `lol.benches` não precisou de mudança (campos novos em `bar.json` são estritamente aditivos).
- **Alheio:** PRs abertos #9, #10 e #11, demais branches remotas/locais e trabalhos paralelos de outros agentes em outras pastas foram preservados intactos. Nenhuma sessão de outro agente alterou o repositório depois de `v2.2.1`.

## Matriz de evidências

| Resultado publicado | Antes e depois | Implementação em bf07e02 | Verificação |
| --- | --- | --- | --- |
| Exibição por uso real | `ensure`/`cdp` e `always_open` abriam janelas vazias ou de `standby.html` por 3+ min. Agora `has_visible_work` inspeciona CDP `/json/list` e X11 `_NET_CLIENT_LIST`/`WM_CLASS`, mantendo recolhido o que não tem conteúdo real. | `rust/src/bench.rs`, `rust/src/views.rs`, `rust/src/tests.rs` | Testes unitários + observação ao vivo em 9 bancadas reais |
| Sincronização imediata | Ações de agente chamavam `ensure`/`dock` forçando viewer; `finish` só atualizava barra. Agora usam `sync`, abrindo na hora em `open`/`navigate`/`launch` e recolhendo na hora em `close`/`finish`. | `rust/src/bench.rs`, `rust/src/control.rs`, `rust/src/web/mod.rs`, `rust/src/main.rs`, `rust/src/views.rs` | Testes unitários + transição ao vivo de `dailywork-campanhas` e `napassarela-mercadolivre` |
| Relógio de atividade íntegro | `resize` (disparado pelo próprio supervisor) e `human-input: false` chamavam `touch_activity`, zerando o tempo ocioso de bancadas vizinhas. Agora são ignorados como housekeeping. | `rust/src/bench.rs` | Revisão do fluxo + reap ao vivo de bancadas ociosas |
| Foco e balanceamento limpos | Auto-coop ao focar na Station renovava trava de 180 s e `rebalance_viewers`/`pick_slot` contavam bancadas recolhidas. Agora só abertura explícita do humano usa janela de graça (60 s) e o balanceamento conta apenas viewers visíveis. | `rust/src/views.rs`, `rust/src/tests.rs` | Testes unitários (`viewer_policy_shows_only_active_visible_work_or_explicit_human_open`) + layout real em Hyprland |
| Prova de revisão no ambiente e docs | `bar.json` não informava a versão do supervisor e `troubleshooting.md` não explicava o recolhimento automático. Agora `bar.json` expõe `engine_version` + `parked`/`viewer_open` e `docs/troubleshooting.md` foi atualizado. | `rust/src/views.rs`, `docs/troubleshooting.md`, `CHANGELOG.md`, `rust/Cargo.toml`, `rust/Cargo.lock` | Leitura direta de `/run/user/1000/agent-bench/bar.json` (`engine_version: "2.2.2"`) |

Todas as linhas estão integradas no candidato `bf07e02`, sem flags desligadas ou dependências extras. Autoria de alta confiança nesta sessão Antigravity (`051f45a1-fb71-4ab7-aa2e-0567d2240dd3`).

## Cobertura de sessões e consumidores

Consulta por caminho, horário desde a base `v2.2.1` (20/12 13:33 BRT) e consumidores na máquina.

| Agente | Fonte e limite da atribuição |
| --- | --- |
| Antigravity | Sessão atual `051f45a1-fb71-4ab7-aa2e-0567d2240dd3`. Implementação completa, testes, deploy local e verificação em produção atribuídos a esta sessão. |
| Codex | `~/.codex/sessions/2026/12/20/` consultado: referências existentes pertencem à `v2.2.1` (anteriores a 13:33) e a missões consumidoras; sem alteração no repo após a base. |
| Pi | `~/.pi/agent/sessions/` consultado: apenas uso consumidor de bancadas (`Combo`, `sfr-resgate-digital`); sem alteração no repo após a base. |
| Hermes | `~/.hermes/sessions/` consultado: sem correspondência de edição em `omarchy-agent-bench` após a base. |
| Claude | `~/.claude/projects/` consultado: 0 arquivos modificados após a base. |
| Grok | `~/.grok/` consultado: 0 arquivos modificados após a base. |
| JCode | `~/.jcode/` consultado: 0 arquivos modificados após a base. |
| Orca | Fonte local indisponível (`~/.orca` ausente). |

Consumidores verificados na máquina (`~/Projects/`, `~/.local/bin/`, `~/.config/systemd/user/`, `~/.config/agent-bench/`, `~/.gemini/skills/`, `~/.agents/skills/`, crontab): nenhum script externo quebra com a mudança. O protocolo do socket `views.sock` preserva todas as ações existentes (`ensure`, `dock`, `peek`, `collaborate`, `coop`, `resume`, `toggle-control`, `status`, `layout`, `bar`, `fit`, `rebalance`, `refresh`) e adiciona `sync`. O widget `lol.benches` (`BarWidget.qml` / `BenchModel.js`) continua lendo `bar.json` normalmente. Sem migração, CI remoto ou servidor externo neste produto local.

## Validação e retorno

- `cargo build --release --locked` — aprovado.
- `cargo test --release --locked` — 36 aprovados, 0 falhas (0,80 s).
- `cargo clippy --locked --all-targets` — 0 erros, 14 avisos (mesmos 14 preexistentes de `v2.2.1`, 0 avisos novos).
- `bash -n install.sh` e `git diff --check` — aprovados sem saída de erro.
- Arte SVG e PNG (`notas.svg` e `notas.png`) geradas via `arte-release.mjs` e conferidas visualmente.

Para restaurar a versão anterior `v2.2.1` (`08f9f68`):

```sh
cd ~/Projects/omarchy-agent-bench && (set -e; d=$(mktemp -d); git archive v2.2.1 rust | tar -x -C "$d"; cargo build --release --locked --manifest-path "$d/rust/Cargo.toml"; b="$HOME/.local/bin/agent-bench"; f=$(mktemp "$b.XXXXXX"); install -m755 "$d/rust/target/release/agent-bench" "$f"; mv -fT "$f" "$b"; systemctl --user restart agent-bench-views.service; "$b" --version)
```

## Produção local e primeiro uso real

- Troca atômica do binário e reinício de `agent-bench-views.service` em **20/12/2026 às 15h38min25s (Brasília)**, janela de parada medida em **0,028 s**.
- Antes do reinício: usuário na workspace 1 (sem `human-control`/`human-coop` ativo) e fila pesada de GPU vazia. Todas as 9 bancadas ativas foram preservadas sem queda de Xvnc ou Chromium.
- Prova de revisão servida pelo ambiente: `~/.local/bin/agent-bench --version` → `agent-bench 2.2.2`; `/run/user/1000/agent-bench/bar.json` (escrito pelo processo vivo `agent-bench-views`) → `"engine_version": "2.2.2"`.
- Primeiro uso real observado logo após o deploy:
  - Abertas com conteúdo real: `cofre` (Cursor, Stripe, SFR, WhatsApp), `dailywork-netally` (abriu automaticamente ao iniciar pesquisa no LinkedIn) e `napassarela-mercadolivre` (abriu automaticamente com páginas do Mercado Livre).
  - Recolhidas automaticamente sem janelas azuis: `dailywork-campanhas` (recolheu sozinha após encerrar a página do Freelancer e voltar ao standby), `cofre-dr-gustavo`, `lbpronto`, `mac79qa`, `napassarela-temu` e `napassarela-tiktok`.
  - Reaper natural confirmado nos logs: `napassarela-amazon-timer(parada)` encerrou por ociosidade real sem reinício espúrio do relógio.
- Ainda não confirmado em uso real pós-deploy: abertura automática de aplicativo/jogo nativo não-Chromium via `launch` e fluxo completo de `peek`/devolução de bancada recolhida (ambos cobertos por testes unitários).
