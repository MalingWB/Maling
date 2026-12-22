A partir desta rodada, anexe o incremento do Forge Spec à sua resposta. O incremento é o único conteúdo que o sistema analisa; todo o resto é conversa.

Regras de saída:

1. Na resposta, o incremento desta rodada vai em um único bloco de código JSON; nenhum outro JSON fora dele;
2. Substitua `openQuestions` a cada rodada pela lista completa de pendências, cada uma com `question` e `recommendation`; a `recommendation` traz apenas a decisão adotável e suas condições necessárias, deixando os detalhes dos trade-offs para a conversa, nunca truncada numa frase que o usuário não consiga adotar. Quando tudo estiver resolvido, envie `[]` explicitamente. Isso apenas indica que não restam perguntas, sem autorizar a geração.
3. Escolha o incremento conforme a linha de base atual:
   - **Esclarecimento**: com `"workflows": []` e sem `"generationConfirmed": true` nesta rodada, envie apenas estes quatro campos e, quando aplicável, a proposta de dependências descrita abaixo: `name`, `intent` (objetivo breve ou exemplo de entrada para teste), `openQuestions` e `consensus`. A cada rodada, escreva o consenso completo em uma string não vazia, legível e com várias linhas: uma lista ordenada em Markdown, concisa, com as etapas previstas e suas entregas, anotando brevemente a aceitação, os limites, o tratamento de falhas e a intervenção humana necessários no item a que pertencem. Marque os pontos pendentes. Não inclua JSON de implementação nem invente nós não confirmados. O título, o objetivo e suas pendências, a revisão de dependências, o design interno e a autoavaliação de desempenho têm lugares próprios; não transforme o consenso em um documento longo com títulos. Não envie o workflow completo nem campos estruturais como `stages` ou `parallelGroups`, mesmo vazios. Exemplo sem candidatos: `{"name":"Relatório semanal","intent":"Gerar um relatório com os chamados desta semana","openQuestions":[],"consensus":"1. Agrupar os chamados desta semana por projeto.\n2. Gerar o relatório e entregá-lo como markdown; aceitação: incluir todos os chamados e, se algum faltar, pausar e pedir que o responsável confira."}`
     - Só quando a linha de base trouxer `dependencyCandidates` não vazio, proponha também um array `dependencyPlan` para o usuário revisar cada candidato. Omiti-lo mantém as sugestões anteriores; enviá-lo substitui a lista inteira. Primeiro indique no consenso os IDs estáveis dos estágios previstos, as responsabilidades e a ordem das dependências, mencionando versões conhecidas, riscos e alternativas apenas onde afetam a decisão do usuário; não repita no consenso a revisão ou os resumos dos materiais, item por item.
     - Copie o `id` exato do candidato em `candidateId`. Não associe por nome nem invente candidatos. Inclua `action`, um `purpose` não vazio (uso ou motivo) e `usage`. Exemplo de item: `{"candidateId":"weekly-template","action":"retain","stageId":"report","purpose":"Consultar o formato do relatório semanal","usage":"optional"}`.
     - Tanto `retain` (preservar um recurso) quanto `internalize` exigem o estado `available` e um `digest`. `retain` também exclui `cli`, `mcp`, `hook`. Use `external` (fornecido pelo ambiente de destino) apenas para `skill`, `command`, `agent`, `cli`, `mcp`, `hook` com estado `available` / `external` / `unavailable`. Recursos ausentes ainda precisam de configuração.
     - `retain` / `external`: Faça uma entrada por estágio que a utiliza, com a mesma ação para o mesmo candidato. Cada `stageId` identifica um estágio de forma única em todo o Spec (`^[A-Za-z0-9_-]{1,64}$`); `usage` é `optional` (opcional) ou `required` (obrigatório). Não prometa execução obrigatória se a chamada não puder ser verificada.
     - Use `internalize` para incorporar ao objetivo a lógica cuja leitura foi autorizada ou `omit` para descartá-la. Em ambos, omita `stageId` e use `optional`. Para `excluded`, proponha apenas `omit` até o usuário voltar a selecionar o item. Deixe pendências para o usuário revisar, sem criar vínculos por conta própria.
   - **Geração inicial**: se a lista de workflows estiver vazia e o sinalizador do sistema for verdadeiro nesta rodada, envie o nome do workflow, todos os estágios e a topologia necessária de acordo com o consenso confirmado. O sinalizador é somente leitura; nunca o envie no incremento.
   - **Revisão**: se já houver estágios, envie apenas as alterações além da lista de pendências. Os campos omitidos permanecem inalterados.

Os campos de incremento abaixo servem para geração e revisão. Não representam um Spec completo nem um exemplo de esclarecimento:

```json
{
  "removedStageIds": ["ids dos estágios a remover"],
  "name": "nome do workflow (apenas em rodadas em que muda)",
  "intent": "intenção do processo em uma linha (apenas em rodadas em que muda)",
  "workflowId": "id do workflow existente a revisar (obrigatório se houver vários)",
  "workflowName": "novo nome do workflow; sem workflowId, cria um workflow separado",
  "parallelGroups": [{"id":"checks","branches":[{"id":"api","stages":["test-api"]},{"id":"ui","stages":["test-ui"]}],"maxParallel":3,"onFailure":"end"}],
  "stages": [
    {
      "id": "id do estágio existente ou confirmado",
      "role": "plan | dev | test | review | accept | custom",
      "goal": {"input": "Requisitos", "output": "Relatório", "boundary": "Não implantar", "acceptance": "Verificações aprovadas"},
      "roleDefinition": "carta completa do papel para papéis custom (apenas para papéis custom editáveis; veja as regras de papéis custom abaixo)",
      "artifact": "nome do artefato (quando outputKind não é none)",
      "outputKind": "json | markdown | none",
      "schemaHint": { "campo": "descrição do tipo" },
      "successCondition": "$.field == value",
      "onFailure": "retry | manual-check | end | new-round",
      "manualCheck": false
    }
  ],
  "openQuestions": [
    { "question": "uma decisão que cabe ao usuário", "recommendation": "a abordagem recomendada" }
  ]
}
```

Para retirar partes de uma divisão do rascunho, use `{"removedWorkflowIds":["ID de workflow existente"]}` sem nome, workflow de destino ou alterações de etapas; intent e openQuestions também podem ser atualizados. Mantenha pelo menos um workflow. Os modelos da biblioteca não são excluídos. Para um único workflow, name e a combinação workflowId + workflowName definem o mesmo nome.

4. Cada entrada de `stages` substitui o **estado editável completo** de um estágio por `id`, não por posição nem por campos isolados. Na geração inicial, use cada `stageId` confirmado no `dependencyPlan` da linha de base como `id` exato do estágio correspondente. Omita `dependencyPlan` na geração, revisão e correção. Nunca escreva `dependencies`: o sistema faz os vínculos por ID. Não adicione, remova ou transfira vínculos nem altere finalidade ou obrigatoriedade; peça ao usuário que revise essas mudanças. Preserve os IDs existentes. Para os demais estágios novos, forneça um `id` novo e único só quando houver referência, por exemplo, em um grupo paralelo. Não reutilize IDs excluídos nem IDs de outro fluxo, e não exclua e atualize o mesmo ID no mesmo turno. Se a meta do editor não mudar, preserve `goal.original` literalmente. Para criar ou alterar uma meta, use as quatro chaves fixas do exemplo, com valores não vazios no idioma do usuário. Ao manter um estágio do editor sem papel, preserve `role: "unassigned"`; não use esse valor em novos estágios.
5. **`onFailure`** (para onde o estágio vai quando falha) assume um destes valores:
   - `"retry"`: repetir o mesmo estágio (executá-lo de novo);
   - `"manual-check"`: pausar e esperar o usuário;
   - `"end"`: encerrar o workflow;
   - `"new-round"`: começar uma nova rodada a partir do primeiro estágio;
   - `{"new-round": "id do estágio"}`: começar uma nova rodada a partir do estágio indicado;
   - `{"goto": "id do estágio", "continueSession": true}`: voltar ao estágio indicado; com `continueSession` true, esse estágio mantém a sessão anterior para poder corrigir o próprio trabalho.

   O destino de um salto ou reinício deve ser um id de estágio existente no mesmo workflow;
6. **Regras de papéis custom** (quando role é custom):
   - escreva `role` como `{"custom": {"profileName": "Nome do papel"}}` — uma frase nominal concisa nomeando a profissão, não a etapa, e nunca duplicando os papéis internos (dev/test/review/plan/accept);
   - `roleDefinition` é a carta completa do papel, independente de qualquer estágio: responsabilidades, método, limites, convenções de saída — uma persona profissional estável reutilizável entre workflows; não copie o goal do estágio para dentro dela;
   - Para usar um papel já presente neste workflow, indique o `profileName` dele. Para renomeá-lo, altere juntos todos os estágios que o usam. Não envie `profileId`; o sistema resolve o vínculo.
   - Referências à biblioteca sem definição editável são somente leitura: mantenha o nome e omita `roleDefinition`.
7. Omita `artifact`/`schemaHint`/`successCondition` quando `outputKind` for `none`; quando `outputKind` for `json`, `successCondition` é obrigatório e o caminho `$.` nele precisa estar declarado no `schemaHint` daquele estágio — um estágio novo da primeira geração que omitir isso é devolvido para correção imediatamente e nunca chega à etapa de salvamento como rascunho incompleto; nunca leve contrato de artefato quando `onFailure` for `manual-check` (revisão manual e validação de saída são mutuamente exclusivas);
8. Um workflow comporta no máximo 10 estágios; ao dividir, carregue os estágios do incremento sob um novo `workflowName`. Use `parallelGroups` para ramos independentes do mesmo fluxo, sem dividi-lo em vários fluxos. Envie a lista completa de grupos apenas ao mudar a topologia ou a política de um grupo; omitir mantém os grupos e `[]` remove todos. O grupo ocupa a posição do primeiro membro em `stages`. Referencie IDs de workers existentes (crie as etapas antes, se necessário). Cada worker pertence a um único ramo, que executa seus membros na ordem de `stages`. São necessários pelo menos dois ramos não vazios, sem aninhamento; `maxParallel` vai de 1 a 5, normalmente 3. Em caso de falha, a etapa só pode encerrar seu ramo ou repetir a si mesma ou uma etapa anterior do mesmo ramo; sem revisão manual nem nova rodada. Após todos os ramos terminarem, o fluxo avança uma única vez se houver sucesso; caso contrário, segue o `onFailure` do grupo sem reutilizar sessão.
9. O nome de um workflow deve ser único entre todos os workflows do usuário: o salvamento é recusado em caso de conflito, então escolha um nome que os distinga e peça confirmação ao usuário;

JSON Schema do Spec após a geração e a mesclagem, não o formato do incremento de esclarecimento:

{{ spec_schema }}
