# Auditoria da versão v2.2.1

20 de dezembro de 2026 · Horários de Brasília

## Alcance

- Produto · omarchy-agent-bench. Base oficial v2.2.0, `926b974d68e38c51804e74df3041637e4b852528`, igual a HEAD e origin/main no inventário, sem divergência. Um checkout em main, dois arquivos Rust alterados, um novo e nada preparado no índice. O candidato de código `d7c0d4ff0d8c927926b49928477e9ef2f5bb7664` descende diretamente da base. A tag v2.2.1 acrescenta apenas documentação e arte.
- Satélites · A orientação controlar-bancada foi publicada em LucasOl-Skills, main, `d298e704`, por patch de seis linhas em checkout isolado. Validação da skill e das 230 skills Omarchy sem erros. Binário local e cópia de retorno fora do Git.
- Alheio · A árvore de sincronização das skills, o Combo, os jogos e os trabalhos dos demais agentes foram preservados. Os PRs 9, 10 e 11 e o ramo doctor-layout-1212 não fazem parte do delta. Os dois ajustes de janela ociosa e layout já constavam da base. As propostas de servidor sem Hyprland e revisão geral de desempenho seguem separadas. Nenhum PR entrou depois da base.

## Matriz de evidências

| Resultado publicado | Antes e depois | Implementação em d7c0d4f | Verificação |
| --- | --- | --- | --- |
| Fechamento | Encerramento forçado deixava resíduos. Xvnc recebe o pedido de saída e o serviço espera antes de forçar. | bench.rs, display.rs | Fechamento e reabertura concorrentes |
| Recuperação | A mera presença de arquivos bloqueava uma vaga. Abertura verifica proprietário, tipo, PID, sockets e identidade dos arquivos sob trava. | display.rs | 110 reservas abandonadas e 10 protegidas, links e socket vivo |
| Lotação | Reinícios a cada dois segundos. A unidade termina normalmente e o chamador recebe a explicação. | bench.rs, display.rs | 120 posições ocupadas em ambiente isolado, lançador simulado |
| Diagnóstico | A fila de GPU não mostrava capacidade de telas. O diagnóstico agora separa os estados. | bench.rs, docs/troubleshooting.md | Consulta real e leitura sem alteração em teste |

Todas as linhas estão integradas, sem opção extra de ativação. Autoria de alta confiança nesta sessão Codex `01a29437-ed87-7e73-a2b9-82f054700bc9`. A inspeção inicial encontrou 110 reservas sem processo entre 120 posições. As 110 foram liberadas. As durações observadas em respostas do Antigravity não medem a espera na GPU.

## Cobertura de sessões e consumidores

Consulta por caminho, datas desde a base e histórico de alterações.

| Agente | Fonte e limite da atribuição |
| --- | --- |
| Codex | Registro da sessão acima e outras referências em sessões locais. Implementação e validação vinculadas à sessão acima. |
| Antigravity | Registros das missões que reportaram falta de tela e depois retomaram testes. Evidência de uso. |
| Pi | Referências locais ao projeto, sem atribuição de código nesta versão. |
| Claude | Diretório local de projetos sem correspondência atribuível no período. |
| Grok | Registros locais sem correspondência atribuível no período. |
| Hermes | Diretório de sessões sem correspondência atribuível nos formatos consultados. |
| JCode | Diretório de sessões sem correspondência atribuível no período. |
| Orca | Fonte local indisponível no caminho consultado. |

A consulta ao índice do arquivo frio trouxe referências anteriores à base. A cobertura não implica que outros agentes nunca trabalharam no projeto. As interfaces usadas pelos lançadores, CLI, MCP, serviços do usuário, Layback, DailyWork e The Last Arrow foram mantidas. A busca em crontab não apontou chamada direta. O diagnóstico ganha campos aditivos. A orientação de erro foi atualizada no guia de operação e no manual. Sem migração, pipeline de Actions ou servidor de aplicação externo neste produto local.

## Validação e retorno

`cargo build --release --locked`, `cargo test --release --locked` (34 aprovados), `cargo clippy --locked --all-targets` (14 avisos, sem erros), `bash -n install.sh` e `git diff --check`. Arte SVG e PNG inspecionada. O teste de lotação executou o serviço e o diagnóstico com um diretório temporário isolado e sem ocupar as telas dos usuários.

Para retornar ao binário de v2.2.0, revisão `926b974`, em instalação padrão, execute em um repositório com a tag disponível.

```sh
cd ~/Projects/omarchy-agent-bench && (set -e; d=$(mktemp -d); git archive v2.2.0 rust | tar -x -C "$d"; cargo build --release --locked --manifest-path "$d/rust/Cargo.toml"; b="$HOME/.local/bin/agent-bench"; f=$(mktemp "$b.XXXXXX"); install -m755 "$d/rust/target/release/agent-bench" "$f"; mv -fT "$f" "$b"; "$b" --version)
```

## Produção local

Troca atômica do binário às 13h32min45s de Brasília, com 16 bancadas ativas e a fila de GPU vazia. Sem interrupção observada ou reinício do supervisor. O instalador completo reescreve unidades locais e foi dispensado. Os processos existentes conservam a revisão anterior até a próxima abertura. A nova bancada informou `engine_version 2.2.1`, `running` e `ok` verdadeiros. O servidor respondeu ao xdpyinfo. As posições 90, 91 e 95 foram reutilizadas em duas rodadas simultâneas. Após fechar os testes, 104 vagas livres e zero reservas abandonadas. Não houve novo erro de tela desde a liberação inicial. O uso natural após a troca não reproduziu a lotação de 120 telas ou a queda que deixa uma reserva. Os testes isolados cobrem esses dois casos.
