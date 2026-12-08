# Auditoria da versão v2.1.0

Data: 2026-12-08

## Base e candidato

- Último GitHub Release: `v0.3.0` (linha Python v1). A linha Rust tem só a tag `v2.0.0` (`5b6d00c`, 28/11/2026), sem GitHub Release. Base usada: tag `v2.0.0`, ancestral da `main`.
- `origin/main` antes do release: `87d1591`, igual à `main` local, sem divergência.
- Candidato: `87d1591` + 3 commits deste release (correção do lock zumbi, monitores reservados/always_open, versão e artefatos).
- Fora do release: branches `v2-rust` (atrás 1 do remoto) e `codex/bancada-tamanho-monitor` não foram integradas; não fazem parte do pedido.

## Matriz de mudanças

| Mudança | Commits / arquivos | Situação | Destino |
| --- | --- | --- | --- |
| Close-here com Hyprland Lua | ac35cbe | integrada | Correções |
| Fila: 1ª vaga em iGPU, VRAM só na 2ª | 0c1e75b | integrada | Correções |
| CDP/CLI mais rápidos, cursor Trusted Types, fill-secret, `Type=notify` | e3c8f40 | integrada | Novidades + Melhorias |
| Página de espera escura, reuso de aba ociosa | 60415e4, a9c4c4c | integrada | Melhorias + Correções |
| READY=1 antes do primeiro scan | aa6a887 | integrada | Melhorias |
| Viewport adaptativo e missões lado a lado | 512f182, d75b5e5 | integrada | Novidades + Melhorias |
| `workspace.id` ausente em XWayland | e98023a | integrada | Correções |
| Layout Station, `[bench_stations]`, rebalance, HiDPI | 87d1591 | integrada | Novidades + Melhorias |
| Lock de Chromium zumbi | `rust/src/bench.rs` (não commitado desde 02/12, sessão Codex de autocura do DailyWork; já estava no binário instalado em 07/12) | integrada neste release | Correções |
| `[station_monitors]`, `always_open` | `config.rs`, `views.rs`, `bench.rs`, `tests.rs` (sessão Claude Code de 08/12) | integrada neste release | Novidades |
| `install.sh` recompila sempre | `install.sh` (08/12) | integrada | Sistemas |

## Sessões

- Claude Code 08/12 (`904f13c1`): pedido do Lucas para a bancada do DailyWork na Station 7, primeiro nos monitores laterais e depois só no da esquerda, sempre aberta; implementou `[station_monitors]`, `always_open`, correção do instalador e este release.
- Codex 02/12 (`rollout-2026-12-02T00-00-31`): autocura do DailyWork; deixou a correção do lock zumbi sem commit.
- Codex 08/12 (`rollout-2026-12-08T09-58-52`): autocura que trocou `dailywork-campanhas` para a Station 10 no config (não no código); revertido no config local.
- Commits de 28/11 a 07/12 vieram de sessões anteriores; autoria de commit é `LucasOl`/`LucasOl1337`, sem prova de qual agente.
- Cobertura: sessões Claude (`~/.claude/projects`) e Codex (`~/.codex/sessions`) buscadas por termos do diff. Hermes, Grok, Orca e Pi não foram varridos individualmente.

## Validações

- `cargo test`: 17 aprovados (revisão final do candidato).
- `cargo build --release`: ok. `cargo clippy --all-targets`: 14 avisos preexistentes, nenhum nas linhas novas.
- `cargo fmt --check`: o repositório já tinha ~170 divergências de formatação antes deste release; as linhas novas estão formatadas. Não reformatado em massa para não misturar mudanças.
- `bash -n install.sh`: ok.
- Prova no PC: viewer `dailywork-campanhas` em ws 19 (HDMI-A-1) ocupando o monitor; `criarNavegador().estado()` do DailyWork devolve `conectado: true, workspace: 19`; demais bancadas em 25/26/27.

## Não aplicável

- Migrations: não existem.
- Deploy: ferramenta local; a "produção" é o binário em `~/.local/bin`, instalado a partir do candidato e com `agent-bench-views.service` reiniciado.

## Pendências

- `always_open` só se comprova na prática depois de 15 min sem uso da bancada.
- Divergências antigas de `cargo fmt` e avisos do clippy continuam.
