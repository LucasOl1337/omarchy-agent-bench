# omarchy-agent-bench v2.1.0

8 de dezembro de 2026

Primeira versão publicada da linha em Rust desde a v2.0.0. As bancadas passaram a se organizar sozinhas pela Station e pelos monitores, a tela de cada bancada se ajusta ao espaço real da janela e um projeto pode ganhar um monitor só dele, com a bancada sempre aberta.

## Novidades

- **Monitor reservado para um projeto** · Em `[station_monitors]` você diz quais monitores de uma Station as bancadas usam, e em que ordem. Elas enchem o primeiro monitor antes de passar ao próximo, e o resto da Station fica livre. Na Station 7, o monitor da esquerda ficou só para as automações do DailyWork, com o app no ultrawide.
- **Bancada que nunca fecha** · Bancadas listadas em `always_open` não fecham o Chromium por ociosidade: a tela fica sempre no mesmo lugar, pronta para a próxima automação.
- **Station por bancada** · `[bench_stations]` põe uma bancada numa Station diferente das outras (a `dailywork-campanhas` vive na Station 7; o resto na 9).
- **Várias missões lado a lado** · Quando 2 a 4 missões trabalham na mesma bancada, as janelas do Chromium se organizam sem sobreposição; com uma só, ela volta a ocupar a tela toda.
- **Senha sem vazar** · `fill-secret` preenche a senha direto do `cofre`, só em `input[type=password]` e na origem HTTPS exata, sem imprimir nem registrar o valor.
- **Cursor do agente ao vivo** · Uma seta com o nome do agente, a missão e a ação mostra o que está acontecendo, inclusive em Google e Gmail (Trusted Types), e não aparece nas capturas.

## Melhorias

- **Sem faixa cinza** · A tela interna da bancada acompanha o tamanho real da janela no Hyprland, inclusive em monitor com escala 1,25.
- **Distribuição pelos monitores** · O `cofre` fica no monitor mais largo e as demais bancadas vão para onde a menor janela fica maior; `agent-bench rebalance` reorganiza na hora.
- **Tela de espera entre missões** · Entre uma missão e outra a bancada mostra uma página escura de espera, reaproveita aba ociosa ao abrir e volta para a espera ao terminar.
- **Comandos mais rápidos** · Caminhos de CDP e da CLI mais curtos, e o supervisor das janelas avisa o systemd que está pronto logo após abrir o socket.

## Correções

- **Chromium zumbi não trava a bancada** · Um Chromium que caiu e ficou zumbi não impede mais reabrir o perfil da bancada.
- **Lista de janelas não quebra** · Cliente XWayland sem número de workspace não derruba mais a leitura das janelas do Hyprland.
- **Fechar aqui no Hyprland Lua** · `close-here` voltou a fechar a janela no Hyprland com configuração em Lua.
- **Fila pesada em notebook** · A primeira vaga da fila abre em notebook com GPU integrada; VRAM livre só é exigida para a segunda.
- **Popup de tradução** · A página de espera não mostra mais o aviso de tradução do Chromium.

## Sistemas

- **Instalador recompila sempre** · `install.sh` roda `cargo build --release` antes de instalar o binário padrão, em vez de reaproveitar um binário antigo de `target/release`.
- **Documentação** · README explica `[bench_stations]`, `[station_monitors]` e `always_open`.

## Atualização

Depois de instalar, reinicie só o supervisor das janelas (`systemctl --user restart agent-bench-views.service`). As bancadas e os perfis seguem rodando; as opções novas valem assim que estiverem no `config.toml`.

## Validação

- 17 testes em Rust aprovados (`cargo test`), com testes novos para monitores reservados e para a leitura do `config.toml`.
- `cargo build --release` e `cargo clippy --all-targets` sem aviso novo nas partes alteradas.
- No PC: bancada `dailywork-campanhas` no monitor da esquerda da Station 7 (ws 19), conferida pelo próprio DailyWork (`conectado`, workspace 19); demais bancadas seguem na Station 9.

Comparação completa: https://github.com/LucasOl1337/omarchy-agent-bench/compare/v2.0.0...v2.1.0
