# omarchy-agent-bench v2.2.1

20 de dezembro de 2026

Uma bancada fechada volta a liberar a tela para a próxima missão. Se uma queda deixar uma reserva abandonada, a próxima abertura pode recuperá-la sem interromper as sessões ativas.

## Melhorias

- **Veja o que está em espera** · `agent-bench doctor NOME` mostra o total de telas, quantas estão livres e quantas podem ser recuperadas. A espera pela GPU aparece separadamente em `fila_waiting`.

## Correções

- **Fechar a bancada devolve a vaga** · O servidor de tela ganha tempo para encerrar e retirar sua reserva antes de qualquer encerramento forçado.
- **Reservas abandonadas voltam a ficar disponíveis** · A abertura de uma nova tela verifica as 120 posições. O serviço preserva reservas de outros usuários, processos vivos, conexões ativas e casos em que não consegue confirmar o abandono.
- **Lotação sem tentativas em série** · Quando faltam telas, o serviço avisa o agente e evita o ciclo automático de reinícios. Aguarde uma vaga e use `agent-bench ensure NOME` com o mesmo nome da missão.

## Atualização

A nova versão vale para serviços iniciados após a atualização. Os que já estavam abertos mantêm sua versão até a próxima abertura normal. O guia de operação compartilhado pelo Codex e pelo Antigravity explica como retomar a missão. Os limites da GPU e o tempo de resposta dos modelos permanecem independentes desta correção.

## Validação

Os 34 testes passaram. Em um teste com 110 reservas abandonadas e dez processos representados por travas válidas, todas as reservas abandonadas foram recuperadas e as dez válidas ficaram intactas. A lotação total foi simulada em ambiente isolado.

A instalação local às 13h32 de Brasília preservou as 16 bancadas abertas. Uma nova bancada informou a versão 2.2.1. Em duas rodadas, três bancadas simultâneas abriram, responderam e devolveram as vagas. A recuperação de reservas e o aviso de lotação total ainda não foram confirmados em uso real após a publicação desta versão.

## Como voltar

Para restaurar o executável da versão anterior v2.2.0 (`926b974`) em uma instalação local padrão, use o comando abaixo. Ajuste o caminho do repositório se necessário. A versão anterior pode voltar a acumular reservas.

```sh
cd ~/Projects/omarchy-agent-bench && (set -e; d=$(mktemp -d); git archive v2.2.0 rust | tar -x -C "$d"; cargo build --release --locked --manifest-path "$d/rust/Cargo.toml"; b="$HOME/.local/bin/agent-bench"; f=$(mktemp "$b.XXXXXX"); install -m755 "$d/rust/target/release/agent-bench" "$f"; mv -fT "$f" "$b"; "$b" --version)
```

[Comparação completa](https://github.com/LucasOl1337/omarchy-agent-bench/compare/v2.2.0...v2.2.1)
