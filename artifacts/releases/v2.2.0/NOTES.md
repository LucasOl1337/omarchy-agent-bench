# omarchy-agent-bench v2.2.0

17 de dezembro de 2026

As bancadas agora podem rodar em outra máquina via SSH com túnel CDP transparente, encerram de vez quando ficam ociosas para devolver RAM e CPU, e o Chromium passa a subir com limites de memória e menos trabalho de fundo.

## Novidades

- **Bancadas remotas via SSH** · Em `[remote_benches]`, uma bancada pode rodar em outro PC enquanto CLI, `agent-bench-web`, MCP e `fill-secret` continuam funcionando localmente por um túnel CDP persistente (`agent-bench-tunnel@`).
- **Parada completa e reciclagem de memória** · Bancadas persistentes ociosas agora param por completo (`stop_idle_seconds`), mantendo perfis e logins no disco e voltando sob demanda; navegadores vazando memória em repouso são reciclados (`browser_recycle_mib`) e `agent-bench reap` mostra a decisão de cada bancada.
- **Station própria com um monitor** · Em `[single_monitor_bench_stations]`, você define uma Station diferente para cada bancada quando o PC está com uma única tela, liberando a Station principal para o app em uso.

## Melhorias

- **Chromium mais leve nas bancadas** · O navegador agora sobe com teto de 8 processos renderer, cache em disco limitado a 64 MiB, heap JS limitado a 1 GiB e serviços de fundo desativados (sync, telemetria, pings e updater de componentes).
- **Janela ociosa sai do alternador** · Bancadas sem missão ativa fecham automaticamente o `vncviewer` na Station — continuando prontas em segundo plano — e reabrem na hora em que voltam a ser usadas, sem tocar na janela em foco nem em `always_open`.

## Correções

- **Reabertura após reinício e reuso de PID** · Locks antigos de perfil do Chromium de antes do boot ou com PID reutilizado por outro processo não bloqueiam mais a abertura da bancada.
- **Diagnóstico fiel ao layout configurado** · `agent-bench doctor` agora valida o workspace contra o layout real da bancada nomeada, eliminando falsos alertas em bancadas com Station própria.

## Sistemas

- **Modo host e origem explícita no túnel CDP** · `cdp_allow_origins` libera apenas origens loopback explícitas no host remoto, `no_viewers = true` mantém a máquina servidora sem janelas de Station e a documentação traz configuração, limites e rollback.
- **Instalador sem recarregar a barra à toa** · `install.sh` agora copia apenas arquivos modificados do widget `lol.benches`, evitando recarregamentos desnecessários do shell do Omarchy.

## Atualização

Execute `./install.sh` e reinicie o supervisor das janelas (`systemctl --user restart agent-bench-views.service`, feito automaticamente pelo instalador). As bancadas abertas continuam rodando; os novos limites do Chromium valem assim que cada bancada reabre o navegador.

## Validação

- 29 testes em Rust aprovados (`cargo test --release`), incluindo cobertura para bancadas remotas, `cdp_allow_origins`, parada por ociosidade, overrides de monitor único, `doctor`, lock após reboot e flags econômicas do Chromium.
- `cargo build --release`, `cargo clippy --all-targets` (sem novos avisos) e `bash -n install.sh` aprovados.
- No PC `lol`: binário v2.2.0 instalado em `~/.local/bin/agent-bench`, `agent-bench-views.service` ativo e `agent-bench reap` validado com as bancadas reais em operação.

Comparação completa: https://github.com/LucasOl1337/omarchy-agent-bench/compare/v2.1.0...v2.2.0
