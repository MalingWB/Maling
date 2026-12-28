## Recursos novos e atualizados

### 1. Salve uma conversa como fluxo de trabalho reutilizável

Se você revisa o código, executa testes de regressão e reúne os resultados antes de cada lançamento, agora pode salvar esse fluxo e reutilizá-lo na próxima vez.

Em uma conversa comum no modo Direct, clique em “Gerar workflow” na barra de título. Para reutilizar uma resposta específica do assistente, clique em “Gerar fluxo de trabalho com esta resposta” abaixo da resposta concluída. Serão incluídas a resposta, a pergunta correspondente e as informações necessárias da solicitação original. As mensagens posteriores ficam de fora. Em conversas de fluxo de trabalho ou no modo AUTO, use essa segunda opção.

![“Gerar workflow” no modo Direct e “Gerar fluxo de trabalho com esta resposta” abaixo de uma resposta do assistente](assets/workflow-from-chat.png)

Você também pode abrir “Funções · Habilidades · Conectores” na barra lateral. Selecione papéis, Skills e plugins em diferentes abas, confira a lista e clique em “Gerar workflow”. É possível editar modelos existentes por meio de uma conversa. Para alterar um modelo integrado, salve uma cópia com outro nome.

![Dois papéis integrados selecionados, um de revisão e outro de testes, com a lista de materiais expandida](assets/workflow-materials.png)

Na aba “Plugins”, selecione um plugin inteiro ou abra os detalhes para filtrar as funções por nome, descrição ou tipo. Depois de selecionar o plugin inteiro, desmarque as funções que quiser excluir. Os filtros mantêm os itens ocultos selecionados. É possível selecionar até 32 itens, e cada plugin inteiro conta como um item.

![Detalhes do plugin com duas Skills e um Agent selecionados e o comando release excluído](assets/plugin-selection.png)

### 2. Revise o plano e os materiais antes de gerar o fluxo de trabalho

1. Acrescente os requisitos ao rascunho preenchido, selecione o Agent e envie a mensagem. Confira o plano e as etapas na “Prévia do workflow”.
2. Em “Decisões”, aceite a recomendação de cada pergunta ou clique em “Resposta própria” para incluir a pergunta no campo de texto. O rascunho atual será preservado. Escreva a resposta e envie quando quiser. Ao aceitar recomendações individualmente ou em conjunto, as perguntas passam para “Decidido” e continuam lá quando você reabre o rascunho.
3. Se houver itens pendentes em “Materiais e ferramentas”, confirme como tratar cada um. Ao escolher “Incorporar à lógica do nó”, o conteúdo do recurso será enviado ao modelo durante a geração. Depois de resolver as pendências, clique em “Confirmar e gerar”.
4. Confira as etapas geradas e as ações em caso de falha. Clique em “Salvar como workflow”. Você pode consultar a conversa e os registros dos testes no “Histórico de geração de fluxos de trabalho”.

![Como responder a uma pergunta e conferir a finalidade do modelo de relatório e o nó que vai usá-lo](assets/workflow-review.png)

O Agent gera fluxos de trabalho em um diretório separado, sem ler automaticamente as instruções do projeto para Agents nem carregar serviços MCP. Você ainda pode usar `@` para referenciar arquivos do projeto ou adicionar uma Skill. As execuções de teste e as normais continuam no projeto.

> [!IMPORTANT]
> Gerar um fluxo de trabalho não concede permissões de execução. Se um nó precisar executar uma CLI, um script ou uma ferramenta MCP, salve o fluxo, confira a operação em “Dependências de execução” e autorize-a separadamente. A permissão pode ser revogada e expira ao sair do aplicativo. Ao reutilizar o modelo em outro projeto, confira novamente os recursos e as permissões.

### 3. Execute ramificações em paralelo e teste o fluxo depois de salvá-lo

No editor de fluxos de trabalho, clique em “Adicionar ramificações paralelas” para revisar o código e executar testes de regressão ao mesmo tempo e depois reunir os resultados. Cada ramificação usa um worktree independente do Git. Antes de iniciar o grupo paralelo, resolva as alterações pendentes de commit no espaço de trabalho principal.

No gráfico somente leitura, selecione uma conexão de sucesso ou falha para ver a condição e o destino. Ao configurar o caminho de falha, você pode distinguir entre repetir apenas o nó atual e executar novamente todo o grupo paralelo.

> [!IMPORTANT]
> **A execução de teste cria uma tarefa real**
> Se o fluxo começar com etapas em sequência, o teste executará apenas a primeira. Se começar com um grupo paralelo, o teste executará todas as ramificações do primeiro grupo e parará no ponto em que elas se encontram. A etapa seguinte de consolidação dos resultados não será executada.

![Prévia de um fluxo em que as ramificações de revisão e de testes de regressão se encontram antes da consolidação dos resultados. No topo, há uma opção para testar o primeiro grupo paralelo](assets/workflow-parallel.png)

### 4. Referencie arquivos em qualquer ponto do texto, escolha um papel por conversa e adicione habilidades a cada mensagem

- **Referenciar arquivos**. Ao iniciar uma conversa ou fazer outra pergunta, digite `@` em qualquer ponto do texto para buscar arquivos no espaço de trabalho. Ao selecionar um arquivo, o texto ao redor é preservado e o cursor fica no ponto de inserção para você continuar escrevendo.
- **Escolher um papel**. Digite `@` no início de uma mensagem no modo Direct e escolha um papel. Ele continuará ativo nas próximas mensagens da conversa. Clique no nome para trocá-lo ou passe o ponteiro sobre ele e clique em “×” para removê-lo.
- **Adicionar habilidades**. Use “+ → Adicionar habilidade” para inserir uma Skill local na posição do cursor. Você pode combinar várias Skills diferentes na mesma mensagem. Para usá-las na mensagem seguinte, selecione-as de novo. Você ainda pode digitar `/` no início da mensagem para chamar comandos do Agent ou selecionar habilidades.

![Em um rascunho que já contém code-review, digite @src para buscar arquivos](assets/composer-file-search.png)

![Após a seleção do arquivo, o campo de mensagem mostra main.rs, code-review e o papel de revisão](assets/composer-role-skill.png)

### 5. A barra de ícones à direita fica sempre visível e os painéis podem abrir em janelas separadas

A barra de ícones à direita continua visível com o painel recolhido. Clique na pasta para alternar entre a árvore de arquivos, as versões de arquivos, os anexos e as diferenças do Git. Clique com o botão direito para escolher um arquivo aberto. A visualização do fluxo, o editor e as configurações do modo AUTO compartilham um ícone que restaura a última aba usada.

![Abas de uma versão de arquivo, um anexo e uma comparação identificada como Git no ícone de pasta](assets/workspace-tabs.png)

Você pode abrir o espaço de trabalho, o editor de arquivos, o controle de versão, o diretório de execução e o navegador em janelas separadas. Ao terminar, clique em “Voltar à janela principal”. Corrigimos um problema que podia deixar a página atual em branco ao separar ou devolver o navegador à janela principal em monitores com escalas diferentes.

Ao conferir as alterações de arquivos na conversa, selecione linhas no Diff somente leitura para copiá-las ou citá-las na conversa. Para desfazer as alterações de um arquivo, clique nele com o botão direito em “Controle de versão → Alterações” e selecione “Descartar alteração”.

> [!CAUTION]
> **Não é possível desfazer o descarte de alterações**
> Ao confirmar, você restaura o arquivo para a versão de `HEAD` tanto na área de preparação quanto no espaço de trabalho. Arquivos novos serão excluídos. Confira o caminho do arquivo e guarde o conteúdo que quiser manter antes de confirmar.

![Barra de ícones fixa à direita e opção “Descartar alteração” no menu de um arquivo no controle de versão](assets/workspace-git.png)

Para identificar a origem dos commits, ative “Marcar commits do Git feitos pelo Maling” em Configurações → Controle de versão. A opção vem desativada. Quando ativada, o painel mostra uma prévia da mensagem com a linha final `Submitted-via: Maling` antes de confirmar o commit. Novas tarefas de desktop solicitam ao Agent que acrescente a mesma linha. As tarefas existentes mantêm a configuração anterior.

![Opção de marcar a origem dos commits do Git, desativada por padrão](assets/git-commit-marker.png)

### 6. Edite Markdown e visualize planilhas e documentos no espaço de trabalho

Abra um arquivo Markdown e escolha “Editar” no canto superior direito. Use a barra de ferramentas para formatar títulos, criar listas de tarefas ou inserir tabelas. Clique na seta ao lado de “Editar” para mudar para “Prévia” ou “Código-fonte”. O aplicativo lembra a última escolha por extensão de arquivo.

![Edição de uma lista de verificação de lançamento com o menu Editar, Prévia e Código-fonte aberto](assets/markdown-editor.png)

> [!NOTE]
> Use “Código-fonte” para editar arquivos com mais de 1 MiB ou com sintaxe que o editor de texto formatado não consegue preservar.

Em arquivos CSV, TSV e XLSX, carregue mais linhas ou vá direto a uma linha específica. Nos arquivos XLSX, você também pode alternar entre planilhas. A visualização de planilhas, PDF e DOCX é somente leitura. Em PDFs, você pode ir até uma página, alterar o zoom ou ajustar a página à largura da janela.

![Pasta de trabalho de testes de regressão com abas de planilhas e controles para carregar mais linhas ou ir até uma linha](assets/workbook-preview.png)

Ao abrir um HTML pela árvore de arquivos, alterne entre o código-fonte e a prévia. A prévia não executa scripts nem carrega recursos da rede. Para ver a página completa, clique no ícone do globo e abra a página no navegador integrado.

### 7. Abra arquivos no seu editor preferido e organize o projeto na árvore de arquivos

Clique com o botão direito em um arquivo, na aba do arquivo, em um número de linha do editor ou em um link de arquivo na conversa. Escolha um aplicativo em “Abrir com”. O último aplicativo usado aparece primeiro. Ao abrir pelo número da linha ou por um link que o inclua, os editores compatíveis vão direto a essa linha.

Em “Configurações → Geral → Aplicativos externos”, altere a ordem dos aplicativos, oculte os que não usa ou selecione um executável local para adicionar um aplicativo personalizado.

![Configurações dos aplicativos externos com controles de ordem e visibilidade dos editores](assets/external-apps.png)

- Recorte ou copie arquivos e pastas e cole na pasta de destino no mesmo espaço de trabalho. Use `Ctrl+Z` para desfazer a movimentação ou a cópia. Clique com o botão direito em uma pasta para abrir um terminal nela ou limitar a pesquisa por nome de arquivo a essa pasta.
- Clique com o botão direito na aba para fixar um arquivo. As abas fixadas ficam abertas ao fechar as outras abas ou as abas à direita. Clique com o botão direito no número de uma linha para copiar o caminho com esse número.
- O editor e os blocos de código das conversas usam as mesmas cores do tema para destacar a sintaxe. O editor também exibe guias de recuo e diferencia as cores dos parênteses, colchetes e chaves por nível de aninhamento.

### 8. Abra um terminal ao lado da conversa e cite mensagens de erro diretamente

Clique em “Terminal e conexões remotas” à direita para abrir um terminal local. Conversas comuns do mesmo projeto podem compartilhar o terminal do espaço de trabalho principal. Cada worktree mantém seus próprios terminais. Se ocorrer um erro, selecione o trecho da saída, clique com o botão direito e escolha “Citar na conversa”. Acrescente sua pergunta e envie a mensagem ao Agent.

Ao mudar de espaço de trabalho ou de worktree, você vê apenas os terminais e os pedidos de autenticação correspondentes. Ao voltar, a última aba selecionada é restaurada.

Agora você pode abrir o painel inteiro do terminal em uma janela separada e criar ou alternar sessões ali. Ao fechar a janela ou devolver o painel à janela principal, os processos continuam em execução e a última seleção é mantida. Apenas uma janela por vez pode controlar cada sessão. Aguarde o fim da conexão ou da autenticação para mover o painel entre janelas. Para citar a saída na conversa, devolva o painel à janela principal.

![Saída de um teste que falhou selecionada no terminal local e opção “Citar na conversa” no menu de contexto](assets/terminal-quote.png)

> [!NOTE]
> As conexões SSH remotas, diretas ou via servidor de salto, estão disponíveis apenas no ambiente de testes controlado da versão para intranet. Gerencie as conexões em “Mais → Conexões” ou crie e selecione uma conexão em “+ → Anexar conexão” no campo de mensagem. Salvar a configuração não inicia a conexão automaticamente.
>
> Na mesma execução de uma tarefa, o Agent reutiliza a conexão SSH com o mesmo destino, mesmo que ela ainda esteja sendo estabelecida ou aguardando autenticação. Os terminais abertos manualmente e as conexões de outras execuções ficam separados. Você pode se desconectar pelo terminal. Se as configurações do destino ou do servidor de salto mudarem, vincule a conexão novamente.

### 9. O quadro do Multica mostra os requisitos e permite revisar o conteúdo e os anexos antes do envio

Em “Requisitos”, cada cartão corresponde a um requisito do Multica e aparece na coluna do status atual. Abra um cartão em andamento para voltar à conversa vinculada. Nos requisitos concluídos que permitem uma nova execução, clique em “Reexecutar”.

1. Clique em “Executar” para ver as instruções da atribuição e o conteúdo original da tarefa em seções separadas. Você pode editar as duas.
2. Nos anexos desnecessários, escolha “Não anexar nesta execução”. Você pode desfazer essa escolha a qualquer momento antes de enviar.
3. Confira o diretório de trabalho e o modo de execução. A tarefa só é assumida e iniciada quando você clica em “Enviar”.

![Exemplo de quadro de requisitos do Multica com a opção “Reexecutar” em um cartão concluído](assets/multica-board.png)

> [!IMPORTANT]
> As tarefas remotas sincronizam os registros de execução com o Multica. Isso inclui suas mensagens e perguntas adicionais, as respostas do Agent, as chamadas de ferramentas e os dados de uso disponíveis. Confira o conteúdo antes de enviar.

Em “Sincronizar SKILLs remotos”, pesquise por nome ou descrição, confira a prévia antes de selecionar os itens e acompanhe o progresso de cada um ou cancele a sincronização. Se o servidor Multica conectado aceitar papéis incluídos no pacote, você também poderá instalar os papéis que faltam junto com o fluxo de trabalho.

### 10. Confira o progresso após uma interrupção e repare o log da sessão

Ao reabrir a conversa, se o aplicativo confirmar que o processo do Agent terminou inesperadamente, o turno que ainda aparecia em processamento será marcado como interrompido. Se o aplicativo fechar durante a edição ou o envio de uma mensagem na fila, ele verificará a entrega ao reabrir a conversa. As mensagens recebidas saem da fila, as demais permanecem nela e o envio automático é pausado.

1. Se o histórico estiver corrompido, você ainda poderá consultar as mensagens verificadas no modo somente leitura. Clique em “Verificar log da sessão”. Se o reparo estiver disponível, confira quantos registros serão mantidos e o horário do último registro verificado.
2. A opção “Fazer backup e reparar” só fica disponível se os registros estiverem intactos, exceto por uma sequência de bytes de valor zero no fim do arquivo. O aplicativo faz uma cópia completa do original, remove esses bytes e verifica se você pode voltar a enviar mensagens.

![Exemplo de reparo com a quantidade de registros que serão mantidos e o horário do último registro verificado](assets/session-log-repair.png)

Reparar apenas o log em “Verificar quadros brutos” mantém o histórico da conversa e as permissões de envio.

> [!WARNING]
> A última ação pode ter surtido efeito mesmo que o resultado não apareça no log. Confira o espaço de trabalho antes de continuar. O reparo não reenvia mensagens nem executa ferramentas novamente de forma automática.

## Melhorias na experiência

### 1. Encontre conversas e edite respostas longas com mais facilidade

- Na barra lateral, clique com o botão direito em uma conversa Direct já lida com pelo menos uma resposta do assistente e escolha “Marcar como não lida”. O status de execução é o mesmo nas conversas fixadas, nos espaços de trabalho e nas conversas recentes.
- Ao responder a uma pergunta do Agent no campo de texto livre, use `Shift + Enter` para inserir uma quebra de linha e `Enter` para enviar. A página inicial e a página da conversa guardam separadamente a altura que você definiu para o campo de mensagem.
- O menu `/` carrega os comandos do Agent e as Skills locais separadamente. Enquanto aguarda os comandos, você já pode selecionar as Skills disponíveis.

### 2. Novas conversas usam o modelo padrão e a origem de cada modelo fica mais clara na hora da troca

- Novas conversas comuns no modo Direct dão preferência ao Agent e ao modelo escolhidos na configuração inicial. Salvar um modelo de fluxo de trabalho compartilhado mantém os padrões do projeto. Para alterá-los, clique em “Definir como padrão para novas conversas de um projeto…”.
- O DeepSeek Harness pode ler os modelos das configurações Desktop e Web. Modelos com o mesmo nome são diferenciados pela origem. Se o Agent recusar a troca, o modelo e as opções já confirmados serão restaurados.
- Os ícones dos Agents integrados mantêm as cores das marcas. No catálogo, CodeBuddy CLI aparece como CodeBuddy Code. Os Plugins do WorkBuddy para desktop podem fornecer materiais para gerar fluxos de trabalho.
- O aplicativo verifica os Agents sob demanda, sem repetir as verificações ao trocar de projeto ou ficar ocioso. Você pode fazer uma nova verificação manual após alterar as configurações. As opções de modelo e de permissões refletem a configuração e o diretório de trabalho atuais.
- Corrigimos um problema no Linux e no macOS que podia dividir argumentos de inicialização salvos que continham espaços e impedir a inicialização do Agent.
- Na versão para intranet, se a criação ou restauração de uma conversa falhar porque o serviço MCP opcional de grafo de código integrado não iniciou, o aplicativo tenta mais uma vez sem esse serviço quando é possível evitar mensagens duplicadas. Essa nova tentativa automática não se aplica à sincronização do histórico externo.

### 3. Vincule conversas mais antigas ao feedback

Nas versões com o recurso de feedback, você pode vincular a conversa atual diretamente ou filtrar por espaço de trabalho, pesquisar pelo título ou pelo ID da tarefa e carregar conversas mais antigas para escolher qual vincular.

Você pode enviar feedback sobre uma conversa com dependências sensíveis do fluxo de trabalho, mas não pode anexar o arquivo da conversa.

### 4. Guias de instalação e atualizações do aplicativo para desktop

- Na configuração inicial da versão para intranet, a opção “Documentação” do Git e do Node.js abre o mesmo guia interno com instruções e pacotes de instalação.
- Se a instalação não iniciar, o aplicativo mantém o pacote de atualização válido para outra tentativa ao sair normalmente ou reiniciar manualmente. Cada pacote gera no máximo uma solicitação automática de reinicialização.
