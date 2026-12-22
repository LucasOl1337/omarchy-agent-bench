# Auditoria da versão v2.3.0

22 de dezembro de 2026 · Horários de Brasília

## Alcance

- **Base:** `v2.2.2` (`c4ab24d`). **Candidato de código:** `ac5ae33`, descendente direto. A tag `v2.3.0` acrescenta só documentação (skill do repositório e estes artefatos).
- **Produto:** `omarchy-agent-bench`.
- **Satélites:** `LucasOl-Skills` (skill `controlar-bancada`, regras novas do `cofre`); fora do Git, nesta máquina: `fixas.txt` do `cofre` com o WhatsApp Web e `MemoryLow=3G` na unidade do `cofre`.
- **Alheio:** mudanças sem commit em `~/.hermes`, `~/Projects/DailyWork` (e seu commit `710a2bd9`) e no restante de `LucasOl-Skills`. Nada disso foi tocado.

## Matriz de evidências

| Resultado | Commit | Sessão | Prova |
| --- | --- | --- | --- |
| Navegador preso pelo registrador de falhas é solto; navegador mudo não para os outros | `3f61f8f` | Claude Code, "Gravação narrada do Combo" | testes |
| Station rápida com muitas missões | `19686be` | Claude Code, "Gravação narrada do Combo" | testes |
| Tela congelada não atrasa pedidos sobre outras | `93df225` | Claude Code, "Uso de CPU e memória RAM" | testes |
| Janelas fechadas enquanto o Combo ocupa a TV | `fe6cf92` | autor não identificado: estava sem commit desde 21/12 e já rodava no binário instalado | testes; commit sem alteração do conteúdo |
| Regras da bancada compartilhada, revezamento, faxina, freio de memória, identificação sem HTTP | `6623f41` | Claude Code, sessão deste release | testes e ensaio em bancadas descartáveis |
| Versão e commit expostos | `ac5ae33` | Claude Code, sessão deste release | `versao` e `bar.json` ao vivo |

## Cobertura de sessões

| Agente | Fonte e resultado |
| --- | --- |
| Claude | `~/.claude/projects`: encontradas as sessões da tabela. |
| Codex | `~/.codex/sessions` de 21 e 22/12: citam o ajuste da TV; autoria não comprovada. |
| Pi | `~/.pi/agent/sessions`: nenhuma sessão relacionada ao intervalo. |
| Hermes | `~/.hermes/sessions`: só registro antigo, de 09/12. |
| Grok | `~/.grok/sessions`: nenhuma sessão relacionada ao intervalo. |
| Orca | fonte indisponível (`~/.orca` ausente). |

## Consumidores conferidos

Unidades do systemd, `~/.local/bin`, `~/.local/libexec`, scripts e plugins do Hermes, skills, DailyWork, Combo, LojaSync, LUCA-AI e TLA-Divulgacao.

- Nenhum serviço ou cron chama `exec`/`launch` no `cofre`.
- LojaSync (`byteHold*`, `testBrowser.mjs`) e `LUCA-AI/scripts/visual-3d/shoot.mjs` conectam de fora ao navegador do `cofre`: seguem funcionando. O modo isolado do LojaSync (`LOJASYNC_TEST_ISOLATED=1`) precisa de bancada própria.
- A unidade `missao-1128-…-gmail` usa `cofre-dr-gustavo`, que não é bancada compartilhada.

## Validação

- `cargo build --release --locked` e `cargo test --locked`: 45 aprovados em `ac5ae33`.
- `cargo clippy --locked`: sem erros.
- Smoke no binário instalado: `exec`/`launch` recusados no `cofre` real, `xdotool getdisplaygeometry` aceito; bancada descartável abriu, navegou, encerrou e foi removida.
- A primeira tentativa do smoke foi recusada por `pc_sem_memoria` (swap cheio naquele minuto); com 15 GiB disponíveis, passou.

## Produção e volta

- 09:39:10: primeira instalação do código de `6623f41`, reiniciando só o supervisor.
- 09:54:33: instalação de `ac5ae33`. `systemctl restart` em 0,16 s; primeira listagem em 8,4 s com carga média acima de 60. `agent-bench@cofre` ativo desde 08:52:16, sem reinício.
- Revisão anterior guardada em `~/.local/bin/agent-bench.bak-6623f41`; comandos de volta nas notas.

## Observado e fora deste release

- `fit resize … os error 11` no journal do supervisor: milhares de ocorrências em 21/12, antes deste código.
- `node` de um atalho do `mise` falha dentro de uma bancada por configuração não confiada; o ambiente passado ao programa não mudou neste release.
- A máquina passou o período com carga média entre 60 e 95 por trabalhos de outras sessões.
