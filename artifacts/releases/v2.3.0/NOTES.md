# omarchy-agent-bench v2.3.0

22 de dezembro de 2026

Os agentes deixam de travar uns aos outros na bancada com os logins compartilhados (`cofre`): ela passa a servir só para abas, cada um espera a sua vez no mouse e no teclado, e um navegador que trava ou cai é recuperado sem esperar ninguém.

## Novidades

- **Cofre só para abas** · Testes, scripts e outros navegadores são recusados no `cofre` com a indicação de abrir uma bancada própria. Ferramentas de janela (captura, clique, clipboard) continuam liberadas.
- **Um agente por vez** · Mouse, teclado, clipboard e tamanho da tela do `cofre` têm revezamento; o segundo agente espera até 25 segundos antes de receber `vez_ocupada`.
- **O cofre se arruma sozinho** · Um navegador derrubado reabre com os sites fixados, abas sem uso há 3 horas são fechadas (fixadas e pendentes ficam) e a missão é avisada de que perdeu a página.
- **Freio quando falta memória** · Uma bancada nova espera até 60 segundos se o PC estiver sem memória e então é recusada com `pc_sem_memoria`. O `cofre` nunca é segurado.

## Correções

- **Navegador congelado não prende mais a bancada** · Quando o Chromium fica preso pelo próprio registrador de falhas, o supervisor o solta em cerca de 10 segundos, mantendo abas e logins.
- **Uma bancada muda não para as outras** · Listar e consultar bancadas seguem respondendo quando um navegador ou uma tela deixa de atender; antes, um único navegador congelado segurou uma consulta por 3 min 26 s.
- **Station continua rápida com muitas missões** · Arquivos de missão só são relidos quando mudam, as bancadas são consultadas em paralelo e o desligamento de ociosas não bloqueia os outros pedidos.
- **Janelas de bancada não invadem a TV do Combo** · Enquanto o Combo ocupa a saída da TV, o supervisor mantém as janelas das bancadas fechadas.

## Sistemas

- **Revisão visível no ambiente** · `agent-bench versao` e o `bar.json` do supervisor passam a informar o commit em execução, além da versão.

## Atualização

Substitua o executável e reinicie `agent-bench-views.service`. As bancadas abertas e seus logins continuam rodando.

Três efeitos só valem depois de um reinício, que esta publicação não fez: a recusa dentro de uma bancada já aberta passa a valer quando ela for reiniciada (a linha de comando e as ferramentas MCP já recusam), e sessões de agente abertas antes da instalação mantêm o comportamento antigo nas ferramentas MCP até serem reabertas.

Sites que devem sobreviver a um reinício do `cofre` vão em `fixas.txt`, na pasta de estado da bancada, um endereço por linha.

Quem rodava um comando dentro do `cofre` (`agent-bench exec cofre -- …`) precisa usar uma bancada própria. Scripts que rodam fora da bancada e só conectam ao navegador dela continuam funcionando.

## Validação

45 testes passaram (`cargo test --locked`), e `cargo clippy --locked` não apontou erros, só avisos de estilo. A recusa no `cofre`, o revezamento, o fechamento de abas paradas, a reabertura do navegador derrubado e a espera por memória foram exercitados em bancadas descartáveis.

A instalação às 09h54min33s de Brasília reiniciou só o supervisor: o comando levou 0,16 s e a primeira listagem completa respondeu 8 s depois, com a máquina sob carga alta. O `cofre` não reiniciou. O supervisor em execução confirma `engine_version: "2.3.0"` e `engine_commit: "ac5ae33"`.

Depois da instalação, a recusa de programas no `cofre` foi confirmada na bancada real e a falta de memória recusou de fato uma bancada nova num pico (ela abriu normalmente minutos depois). **Ainda não confirmado em uso por outros agentes:** o revezamento, o fechamento de abas paradas (começa após 3 horas) e a reabertura automática do `cofre`.

## Como voltar

Para a revisão que estava no ar antes desta publicação (`6623f41`), nesta máquina:

```sh
cp ~/.local/bin/agent-bench.bak-6623f41 ~/.local/bin/agent-bench.novo && mv ~/.local/bin/agent-bench.novo ~/.local/bin/agent-bench && systemctl --user restart agent-bench-views.service
```

Para a última versão publicada antes desta, `v2.2.2`:

```sh
cd ~/Projects/omarchy-agent-bench && (set -e; d=$(mktemp -d); git archive v2.2.2 rust | tar -x -C "$d"; cargo build --release --locked --manifest-path "$d/rust/Cargo.toml"; b="$HOME/.local/bin/agent-bench"; f=$(mktemp "$b.XXXXXX"); install -m755 "$d/rust/target/release/agent-bench" "$f"; mv -fT "$f" "$b"; systemctl --user restart agent-bench-views.service; "$b" --version)
```

[Comparação completa](https://github.com/LucasOl1337/omarchy-agent-bench/compare/v2.2.2...v2.3.0)
