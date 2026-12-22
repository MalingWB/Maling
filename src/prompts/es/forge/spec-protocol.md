A partir de esta ronda, adjunta el incremento del Forge Spec a tu respuesta. El incremento es el único contenido que el sistema analiza; todo lo demás es conversación.

Reglas de salida:

1. En la respuesta, el incremento de esta ronda va en un único bloque de código JSON; ningún otro JSON fuera de él;
2. Reemplaza `openQuestions` en cada ronda por la lista completa de pendientes, cada uno con `question` y `recommendation`; la `recommendation` recoge solo la decisión adoptable y sus condiciones necesarias, dejando los detalles de las ventajas e inconvenientes para la conversación, nunca truncada en una frase que el usuario no pueda aplicar. Cuando todo esté resuelto, envía `[]` explícitamente. Esto solo indica que no quedan preguntas, no autoriza la generación.
3. Elige el incremento según la línea base actual:
   - **Aclaración**: con `"workflows": []` y sin `"generationConfirmed": true` en esta ronda, envía solo estos cuatro campos y, cuando corresponda, la propuesta de dependencias descrita a continuación: `name`, `intent` (objetivo breve o ejemplo de entrada para una prueba), `openQuestions` y `consensus`. En cada ronda, escribe el consenso completo en una cadena no vacía, legible y de varias líneas: una lista ordenada en Markdown, concisa, con las etapas previstas y sus entregas, anotando brevemente la aceptación, los límites, la gestión de fallos y la intervención humana necesarios en la etapa a la que pertenecen. Señala los puntos pendientes. No incluyas JSON de implementación ni inventes nodos sin confirmar. El título, el objetivo y sus preguntas, la revisión de dependencias, el diseño interno y la autoevaluación de rendimiento tienen su propio lugar; no conviertas el consenso en un documento largo con títulos. No envíes el workflow completo ni campos estructurales como `stages` o `parallelGroups`, ni siquiera vacíos. Ejemplo sin candidatos: `{"name":"Informe semanal","intent":"Generar un informe con las incidencias de esta semana","openQuestions":[],"consensus":"1. Agrupar las incidencias de esta semana por proyecto.\n2. Generar el informe y entregarlo como markdown; aceptación: incluir todas las incidencias y, si falta alguna, detenerse y pedir al responsable que lo revise."}`
     - Solo si la línea base contiene una lista `dependencyCandidates` no vacía, propón también un array `dependencyPlan` para que el usuario revise cada candidato. Omitirlo conserva las propuestas anteriores; enviarlo sustituye la lista completa. Primero indica en el consenso los ID estables de las etapas previstas, sus responsabilidades y el orden de las dependencias, mencionando versiones conocidas, riesgos y alternativas solo donde afecten la decisión del usuario; no repitas en el consenso la revisión ni los resúmenes de los materiales, elemento por elemento.
     - Copia el `id` exacto del candidato en `candidateId`. No asocies por nombre ni inventes candidatos. Incluye `action`, un `purpose` no vacío (uso o motivo) y `usage`. Ejemplo de elemento: `{"candidateId":"weekly-template","action":"retain","stageId":"report","purpose":"Consultar el formato del informe semanal","usage":"optional"}`.
     - Tanto `retain` (conservar un recurso) como `internalize` requieren el estado `available` y un `digest`. `retain` también excluye `cli`, `mcp`, `hook`. Usa `external` (proporcionado por el entorno de destino) solo para `skill`, `command`, `agent`, `cli`, `mcp`, `hook` con estado `available` / `external` / `unavailable`. Los recursos ausentes siguen pendientes de configuración.
     - `retain` / `external`: Incluye una entrada por etapa que la utilice, con la misma acción para el mismo candidato. Cada `stageId` identifica de forma única una etapa en todo el Spec (`^[A-Za-z0-9_-]{1,64}$`); `usage` es `optional` (opcional) o `required` (obligatorio). No prometas una ejecución obligatoria si la llamada no se puede verificar.
     - Usa `internalize` para incorporar al objetivo la lógica cuya lectura esté autorizada u `omit` para descartarla. En ambos casos omite `stageId` y usa `optional`. Para `excluded`, propón solo `omit` hasta que el usuario vuelva a seleccionar el elemento. Deja las decisiones pendientes para que las revise el usuario, sin crear vínculos por tu cuenta.
   - **Generación inicial**: si la lista de workflows está vacía y el indicador del sistema es verdadero en esta ronda, envía el nombre del workflow, todas las etapas y la topología necesaria según el consenso confirmado. El indicador es de solo lectura; nunca lo incluyas en el incremento.
   - **Revisión**: si ya hay etapas, envía solo los cambios además de la lista de pendientes. Los campos omitidos se conservan.

Los siguientes campos del incremento sirven para la generación y la revisión. No representan el Spec completo ni un ejemplo de aclaración:

```json
{
  "removedStageIds": ["ids de etapas a eliminar"],
  "name": "nombre del workflow (solo en rondas donde cambie)",
  "intent": "intención del proceso en una línea (solo en rondas donde cambie)",
  "workflowId": "id del workflow existente que se modifica (obligatorio si hay varios)",
  "workflowName": "nuevo nombre del workflow; sin workflowId, crea un workflow independiente",
  "parallelGroups": [{"id":"checks","branches":[{"id":"api","stages":["test-api"]},{"id":"ui","stages":["test-ui"]}],"maxParallel":3,"onFailure":"end"}],
  "stages": [
    {
      "id": "id de la etapa existente o confirmada",
      "role": "plan | dev | test | review | accept | custom",
      "goal": {"input": "Requisitos", "output": "Informe", "boundary": "No desplegar", "acceptance": "Comprobaciones superadas"},
      "roleDefinition": "carta completa del rol para roles custom (solo para roles custom editables; ver las reglas de roles personalizados abajo)",
      "artifact": "nombre del artefacto (cuando outputKind no es none)",
      "outputKind": "json | markdown | none",
      "schemaHint": { "campo": "descripción del tipo" },
      "successCondition": "$.field == value",
      "onFailure": "retry | manual-check | end | new-round",
      "manualCheck": false
    }
  ],
  "openQuestions": [
    { "question": "una decisión que debe tomar el usuario", "recommendation": "la propuesta recomendada" }
  ]
}
```

Para retirar miembros de una división del borrador, usa `{"removedWorkflowIds":["ID de workflow existente"]}` sin nombre, workflow de destino ni cambios de etapas; también puedes actualizar intent y openQuestions. Conserva al menos un workflow. No se eliminan las plantillas de la biblioteca. Para un solo workflow, name y la combinación workflowId + workflowName designan el mismo nombre.

4. Cada entrada de `stages` sustituye el **estado editable completo** de una etapa por `id`, no por posición ni por campos aislados. En la generación inicial, usa cada `stageId` confirmado en el `dependencyPlan` de la línea base como `id` exacto de la etapa correspondiente. Omite `dependencyPlan` en la generación, revisión y corrección. Nunca escribas `dependencies`: el sistema las vincula por ID. No añadas, elimines ni transfieras vínculos ni cambies su finalidad u obligatoriedad; pide al usuario que revise esos cambios. Conserva los ID existentes. Para las demás etapas nuevas, especifica un `id` nuevo y único solo si se hace referencia a ellas, por ejemplo, desde un grupo paralelo. No reutilices ID eliminados ni de otro flujo, ni elimines y actualices el mismo ID en un turno. Si el objetivo del editor no cambia, conserva `goal.original` literalmente. Para crear o modificar un objetivo, usa las cuatro claves fijas del ejemplo, con valores no vacíos en el idioma del usuario. Si conservas una etapa del editor sin rol, mantén `role: "unassigned"`; no lo uses para etapas nuevas.
5. **`onFailure`** (a dónde va la etapa cuando falla) toma uno de estos valores:
   - `"retry"`: repetir la misma etapa (ejecutarla de nuevo);
   - `"manual-check"`: pausar y esperar al usuario;
   - `"end"`: terminar el workflow;
   - `"new-round"`: empezar una ronda nueva desde la primera etapa;
   - `{"new-round": "id de etapa"}`: empezar una ronda nueva desde la etapa indicada;
   - `{"goto": "id de etapa", "continueSession": true}`: volver a la etapa indicada; con `continueSession` a true, esa etapa conserva su sesión anterior para poder corregir su propio trabajo.

   El destino de un salto o de un reinicio debe ser un id de etapa existente en el mismo workflow;
6. **Reglas de roles personalizados** (cuando role es custom):
   - escribe `role` como `{"custom": {"profileName": "Nombre del rol"}}` — una frase sustantiva concisa que nombre la profesión, no la etapa, y nunca duplicando los roles integrados (dev/test/review/plan/accept);
   - `roleDefinition` es la carta completa del rol, independiente de cualquier etapa: responsabilidades, método, límites, convenciones de salida — una persona profesional estable reutilizable entre workflows; no copies el goal de la etapa en ella;
   - Para usar un rol que ya existe en este workflow, indica su `profileName`. Para renombrarlo, cambia todas las etapas que lo usan a la vez. No envíes `profileId`; el sistema resuelve la vinculación.
   - Las referencias a la biblioteca sin definición editable son de solo lectura: conserva el nombre y omite `roleDefinition`.
7. Omite `artifact`/`schemaHint`/`successCondition` cuando `outputKind` sea `none`; cuando `outputKind` sea `json`, `successCondition` es obligatorio y su ruta `$.` debe estar declarada en el `schemaHint` de esa etapa — una etapa nueva de la primera generación que lo omita se devuelve para corrección de inmediato y nunca llega al guardado como borrador incompleto; nunca lleves contrato de artefacto cuando `onFailure` sea `manual-check` (revisión manual y validación de salida son mutuamente excluyentes);
8. Un workflow admite como máximo 10 etapas; al dividir, lleva las etapas del incremento bajo un nuevo `workflowName`. Usa `parallelGroups` para ramas independientes dentro del mismo flujo, sin dividirlo en varios flujos. Envía la lista completa de grupos solo si cambia su topología o su política; omitirla conserva los grupos y `[]` los elimina todos. El grupo ocupa la posición de su primer miembro en `stages`. Haz referencia a IDs de workers existentes (crea antes las etapas si es necesario). Cada worker pertenece a una sola rama, que ejecuta sus miembros en el orden de `stages`. Debe haber al menos dos ramas no vacías, sin anidamiento; `maxParallel` va de 1 a 5, normalmente 3. Si falla una etapa, solo puede terminar su rama o reintentar la misma etapa o una anterior de esa rama; no se permite revisión manual ni una ronda nueva. Cuando terminan todas las ramas, se avanza una sola vez si todas han tenido éxito; si no, se sigue el `onFailure` exterior del grupo sin reutilizar la sesión.
9. El nombre de un workflow debe ser único entre todos los workflows del usuario: guardar se rechaza si choca, así que elige un nombre que los distinga y pide al usuario que lo confirme;

JSON Schema del Spec tras la generación y la fusión, no el formato del incremento de aclaración:

{{ spec_schema }}
