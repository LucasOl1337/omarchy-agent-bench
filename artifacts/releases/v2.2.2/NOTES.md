# omarchy-agent-bench v2.2.2

20 de dezembro de 2026

As Stations das bancadas agora mostram apenas o que realmente está sendo usado na tela. Bancadas vazias ou paradas na tela azul de espera ficam recolhidas em segundo plano enquanto o servidor gráfico e o navegador continuam prontos para o próximo uso.

## Melhorias

- **Só o que está em uso aparece na Station** · O supervisor verifica o conteúdo real da bancada antes de manter a janela aberta: páginas reais no navegador ou aplicativos e jogos visíveis abrem automaticamente; telas azuis vazias ou paradas em espera ficam recolhidas, inclusive em bancadas `always_open` (cujo Chromium segue aquecido nos bastidores).
- **Abertura e recolhimento imediatos** · Abrir ou navegar para um site real exibe a janela na hora, sem exibir tela azul antes. Ao encerrar a última aba com `close` ou `finish`, a janela recolhe imediatamente em vez de esperar minutos parada.
- **Versão exposta ao vivo pelo supervisor** · O arquivo `bar.json` agora informa `engine_version` diretamente a partir do serviço `agent-bench-views` em execução, além dos estados `parked` e `viewer_open` de cada bancada.

## Correções

- **Redimensionar vizinhas não zera mais o tempo ocioso** · Ajustes internos de tamanho de janela e a devolução automática de foco não atualizam mais o relógio de atividade da bancada, evitando que janelas paradas permaneçam abertas indefinidamente.
- **Entrar na Station não prende janelas vazias** · O modo cooperativo ativado automaticamente ao focar uma janela não estende mais uma trava de 3 minutos; apenas ações explícitas do humano (`visit`, `peek`, `collaborate`, `dock`) abrem e mantêm uma bancada vazia por um breve intervalo.
- **Balanceamento só conta janelas visíveis** · Bancadas recolhidas não ocupam mais espaço no cálculo de distribuição entre monitores, liberando toda a área útil para as bancadas realmente ativas.

## Atualização

A atualização exige apenas substituir o executável e reiniciar o serviço `agent-bench-views.service`. As bancadas já abertas (`agent-bench@*.service`) e seus navegadores continuam rodando sem interrupção; bancadas novas ou reiniciadas já sobem também com a correção do relógio interno de atividade. O guia `docs/troubleshooting.md` foi atualizado para documentar o recolhimento automático.

## Validação

Todos os 36 testes passaram em modo release (`cargo test --release --locked`), incluindo novos testes para classificação de páginas reais vs. standby, janelas X11 de aplicativos vs. Chromium e política de exibição de janelas. `cargo clippy --locked --all-targets` manteve apenas os 14 avisos preexistentes, sem novos alertas, e `bash -n install.sh` e `git diff --check` passaram sem erros.

A instalação local às 15h38min25s de Brasília reiniciou apenas o supervisor em 0,028 s, preservando as 9 bancadas em execução. O próprio serviço confirmou `engine_version: "2.2.2"` em `bar.json`. Em uso real imediato, `cofre`, `dailywork-netally` (LinkedIn) e `napassarela-mercadolivre` abriram automaticamente com conteúdo ativo, enquanto `dailywork-campanhas` (após encerrar o Freelancer) e outras 5 bancadas em espera recolheram sozinhas sem janelas azuis. A abertura automática para jogos/aplicativos nativos não-Chromium e o retorno via `peek` em bancada recolhida ainda não foram confirmados em uso real após a publicação desta versão (cobertos em testes unitários).

## Como voltar

Para restaurar o executável e o supervisor da versão anterior v2.2.1 (`08f9f68`) em uma instalação local padrão, use o comando abaixo. Ajuste o caminho do repositório se necessário.

```sh
cd ~/Projects/omarchy-agent-bench && (set -e; d=$(mktemp -d); git archive v2.2.1 rust | tar -x -C "$d"; cargo build --release --locked --manifest-path "$d/rust/Cargo.toml"; b="$HOME/.local/bin/agent-bench"; f=$(mktemp "$b.XXXXXX"); install -m755 "$d/rust/target/release/agent-bench" "$f"; mv -fT "$f" "$b"; systemctl --user restart agent-bench-views.service; "$b" --version)
```

[Comparação completa](https://github.com/LucasOl1337/omarchy-agent-bench/compare/v2.2.1...v2.2.2)
