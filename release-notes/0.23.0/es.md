## Funciones nuevas y actualizadas

### 1. Guarda una conversación como flujo de trabajo reutilizable

Si antes de cada lanzamiento revisas el código, ejecutas pruebas de regresión y recopilas los resultados, ahora puedes guardar ese flujo y reutilizarlo la próxima vez.

En una conversación normal en modo Direct, haz clic en «Generar workflow» en la barra de título. Para reutilizar una respuesta concreta del asistente, haz clic en «Generar flujo de trabajo con esta respuesta» debajo de la respuesta completa. Se incluyen la respuesta, su pregunta y la información necesaria de la solicitud original. Se excluyen los mensajes posteriores. En las conversaciones de flujo de trabajo o en modo AUTO, usa esta segunda opción.

![«Generar workflow» en Direct y «Generar flujo de trabajo con esta respuesta» debajo de una respuesta del asistente](assets/workflow-from-chat.png)

También puedes abrir «Roles · Habilidades · Conectores» en la barra lateral. Selecciona roles, Skills y complementos en distintas pestañas, revisa la lista y haz clic en «Generar workflow». Puedes modificar las plantillas existentes mediante una conversación. Si editas una plantilla integrada, guarda una copia con otro nombre.

![Dos roles integrados seleccionados, uno de revisión y otro de pruebas, con la lista de materiales desplegada](assets/workflow-materials.png)

En la pestaña «Complementos», selecciona un complemento entero o abre sus detalles para filtrar las funciones por nombre, descripción o tipo. Tras seleccionar todo el complemento, desmarca las funciones que quieras excluir. Los filtros mantienen seleccionados los elementos ocultos. Puedes elegir hasta 32 elementos y cada complemento entero cuenta como uno.

![Detalles del complemento con dos Skills y un Agent seleccionados y el comando release excluido](assets/plugin-selection.png)

### 2. Revisa el plan y los materiales antes de generar el flujo de trabajo

1. Añade los requisitos al borrador, elige el Agent y envía el mensaje. Revisa el plan y los pasos en «Vista previa del workflow».
2. En «Decisiones», puedes aceptar cada recomendación o hacer clic en «Respuesta propia» para añadir la pregunta al cuadro de texto. Se conserva el borrador. Escribe la respuesta y envíala cuando quieras. Al aceptar recomendaciones de forma individual o en bloque, las preguntas pasan a «Decidido» y siguen allí cuando vuelves a abrir el borrador.
3. Si hay elementos pendientes en «Materiales y herramientas», confirma cómo tratar cada uno. Al elegir «Incorporar a la lógica del nodo», el contenido del recurso se envía al modelo durante la generación. Una vez resueltas las cuestiones pendientes, haz clic en «Confirmar y generar».
4. Revisa los pasos generados y las acciones en caso de fallo. Haz clic en «Guardar como workflow». Puedes volver a consultar la conversación y los registros de las pruebas en el «Historial de generación de flujos de trabajo».

![Cómo responder a una pregunta y comprobar para qué se usará la plantilla del informe y en qué nodo](assets/workflow-review.png)

El Agent genera los flujos de trabajo en un directorio independiente, sin leer automáticamente las instrucciones del proyecto para Agents ni cargar servicios MCP. Puedes seguir usando `@` para citar archivos del proyecto o añadir una Skill. Las ejecuciones de prueba y las normales siguen teniendo lugar en el proyecto.

> [!IMPORTANT]
> Generar un flujo de trabajo no concede permisos de ejecución. Si un nodo debe ejecutar una CLI, un script o una herramienta MCP, guarda el flujo, revisa la operación en «Dependencias de ejecución» y autorízala por separado. Puedes revocar el permiso en cualquier momento. Caduca al salir de la aplicación. Si reutilizas la plantilla en otro proyecto, vuelve a comprobar los recursos y permisos.

### 3. Ejecuta ramas del flujo en paralelo y prueba el flujo después de guardarlo

En el editor de flujos de trabajo, haz clic en «Añadir ramas paralelas» para revisar el código y ejecutar las pruebas de regresión a la vez y después recopilar los resultados. Cada rama usa un worktree de Git independiente. Antes de iniciar el grupo paralelo, resuelve los cambios pendientes de commit en el espacio de trabajo principal.

En el gráfico de solo lectura, selecciona una conexión de éxito o fallo para ver la condición y el destino. Al configurar una ruta de fallo, puedes distinguir entre reintentar solo el nodo actual y volver a ejecutar todo el grupo paralelo.

> [!IMPORTANT]
> **La prueba crea una tarea real**
> Si el flujo empieza con pasos en serie, la prueba solo ejecuta el primero. Si empieza con un grupo paralelo, ejecuta todas las ramas del primer grupo y se detiene donde confluyen. El paso posterior de recopilación de resultados no se ejecuta.

![Vista previa de un flujo donde las ramas de revisión y pruebas de regresión confluyen antes de recopilar los resultados. En la parte superior se puede probar el primer grupo paralelo](assets/workflow-parallel.png)

### 4. Menciona archivos en cualquier parte del texto, elige un rol por conversación y añade habilidades a cada mensaje

- **Mencionar archivos**. Al iniciar una conversación o hacer otra pregunta, escribe `@` en cualquier parte del texto para buscar archivos en el espacio de trabajo. Al elegir un archivo, se conserva el texto anterior y posterior y el cursor queda en el punto de inserción para que puedas seguir escribiendo.
- **Elegir un rol**. Escribe `@` al principio de un mensaje en modo Direct y elige un rol. Se mantendrá activo en los siguientes mensajes de la conversación. Haz clic en el nombre para cambiarlo o pasa el puntero por encima y haz clic en «×» para quitarlo.
- **Añadir habilidades**. Usa «+ → Añadir habilidad» para insertar una Skill local donde está el cursor. Puedes combinar varias Skills distintas en un mensaje. Para usarlas en el siguiente, vuelve a seleccionarlas. También puedes seguir escribiendo `/` al principio del mensaje para usar comandos del Agent o elegir habilidades.

![En un borrador que ya incluye code-review, escribe @src para buscar archivos](assets/composer-file-search.png)

![Tras elegir el archivo, el campo de mensaje muestra main.rs, code-review y el rol de revisión](assets/composer-role-skill.png)

### 5. La barra de iconos de la derecha queda siempre visible y los paneles se pueden abrir en ventanas independientes

La barra de iconos de la derecha sigue visible al contraer el panel. Haz clic en la carpeta para cambiar entre el árbol de archivos, las versiones de archivos, los adjuntos y las diferencias de Git. Haz clic con el botón derecho para elegir un archivo abierto. La vista del flujo, el editor y la configuración de AUTO comparten un icono que restaura la última pestaña utilizada.

![Pestañas de una versión de archivo, un adjunto y una comparación marcada con Git bajo el icono de carpeta](assets/workspace-tabs.png)

Puedes abrir el espacio de trabajo, el editor de archivos, el control de código fuente, el directorio de ejecución y el navegador en ventanas independientes. Al terminar, haz clic en «Volver a la ventana principal». Se ha corregido un problema que podía dejar en blanco la página actual al separar el navegador o devolverlo a la ventana principal entre pantallas con distintas escalas.

Al revisar los cambios de archivos en una conversación, selecciona líneas en el Diff de solo lectura para copiarlas o citarlas en la conversación. Para descartar los cambios de un archivo, haz clic en él con el botón derecho en «Control de código fuente → Cambios» y elige «Descartar cambio».

> [!CAUTION]
> **No se puede deshacer el descarte de cambios**
> Al confirmar, se restaura la versión de `HEAD` del archivo tanto en el área de preparación como en el espacio de trabajo. Los archivos nuevos se eliminan. Antes de confirmar, comprueba la ruta del archivo y guarda el contenido que quieras conservar.

![Barra de iconos fija a la derecha y opción «Descartar cambio» en el menú de un archivo en el control de código fuente](assets/workspace-git.png)

Para identificar el origen de los commits, activa «Marcar los commits de Git realizados con Maling» en Configuración → Control de código fuente. La opción está desactivada por defecto. Al activarla, el panel muestra una vista previa del mensaje con la línea final `Submitted-via: Maling` antes de confirmar el commit. Las nuevas tareas de escritorio piden al Agent que añada la misma línea. Las tareas existentes conservan su configuración.

![Opción para marcar los commits de Git, desactivada por defecto](assets/git-commit-marker.png)

### 6. Edita Markdown y consulta hojas de cálculo y documentos en el espacio de trabajo

Abre un archivo Markdown y elige «Editar» arriba a la derecha. Usa la barra de herramientas para dar formato a los títulos, crear listas de tareas o insertar tablas. Pulsa la flecha junto a «Editar» para cambiar a «Vista previa» o «Código fuente». La aplicación recuerda la última opción para cada extensión de archivo.

![Edición de una lista de comprobaciones previas al lanzamiento con el menú Editar, Vista previa y Código fuente abierto](assets/markdown-editor.png)

> [!NOTE]
> Cambia a «Código fuente» para editar archivos de más de 1 MiB o con sintaxis que el editor de texto enriquecido no pueda conservar.

En los archivos CSV, TSV y XLSX puedes cargar más filas o ir a una fila concreta. En XLSX también puedes cambiar de hoja. Las hojas de cálculo y los archivos PDF y DOCX se abren en modo de solo lectura. En PDF puedes ir a una página, cambiar el zoom o ajustar la página al ancho de la ventana.

![Libro de pruebas de regresión con pestañas de hojas y controles para cargar más filas o ir a una fila concreta](assets/workbook-preview.png)

Al abrir un archivo HTML desde el árbol de archivos, puedes alternar entre el código fuente y la vista previa. La vista previa no ejecuta scripts ni carga recursos de red. Para ver la página completa, haz clic en el icono del globo y ábrela en el navegador integrado.

### 7. Abre archivos con tu editor habitual y organiza el proyecto en el árbol de archivos

Haz clic con el botón derecho en un archivo, en su pestaña, en un número de línea del editor o en un enlace a un archivo en la conversación. Elige una aplicación en «Abrir con». La última que usaste aparece primero. Si abres el archivo desde un número de línea o un enlace que lo incluya, los editores compatibles irán directamente a esa línea.

En «Configuración → General → Aplicaciones externas» puedes cambiar el orden de las aplicaciones, ocultarlas o seleccionar un ejecutable local para añadir una aplicación personalizada.

![Configuración de aplicaciones externas con controles para ordenar y mostrar u ocultar editores](assets/external-apps.png)

- Corta o copia archivos y carpetas y pégalos en la carpeta de destino del mismo espacio de trabajo. Usa `Ctrl+Z` para deshacer el traslado o la copia. Haz clic con el botón derecho en una carpeta para abrir un terminal allí o limitar la búsqueda por nombre de archivo a esa carpeta.
- Haz clic con el botón derecho en una pestaña para fijar el archivo. Las pestañas fijadas permanecen abiertas al cerrar las demás o las de la derecha. Haz clic con el botón derecho en un número de línea para copiar la ruta con ese número.
- El editor y los bloques de código de las conversaciones usan los mismos colores del tema para resaltar la sintaxis. El editor también muestra guías de sangría y distingue los paréntesis, corchetes y llaves por color según el nivel de anidamiento.

### 8. Abre un terminal junto a la conversación y cita los mensajes de error directamente

Haz clic en «Terminal y conexiones remotas» a la derecha para abrir un terminal local. Las conversaciones normales del mismo proyecto pueden compartir el terminal del espacio de trabajo principal. Cada worktree conserva sus propios terminales. Si aparece un error, selecciona el fragmento de la salida, haz clic con el botón derecho y elige «Citar en la conversación». Añade tu pregunta y envía el mensaje al Agent.

Al cambiar de espacio de trabajo o de worktree, solo verás los terminales y las solicitudes de autenticación correspondientes. Al volver, se recupera la última pestaña seleccionada.

Ahora puedes abrir todo el panel del terminal en una ventana independiente y crear sesiones o cambiar entre ellas. Al cerrarla o devolver el panel a la ventana principal, los procesos siguen activos y se conserva la última selección. Solo una ventana puede controlar cada sesión a la vez. Espera a que termine la conexión o la autenticación para mover el panel entre ventanas. Para citar la salida en la conversación, devuelve el panel a la ventana principal.

![Salida de una prueba fallida seleccionada en el terminal local y opción «Citar en la conversación» en el menú contextual](assets/terminal-quote.png)

> [!NOTE]
> Las conexiones SSH remotas, directas o mediante un servidor de salto, solo están disponibles en el entorno de pruebas controlado de la versión para intranet. Gestiona las conexiones en «Más → Conexiones» o crea y selecciona una en «+ → Adjuntar conexión» en el campo de mensaje. Guardar la configuración no inicia la conexión automáticamente.
>
> En una misma ejecución de la tarea, el Agent reutiliza su conexión SSH al mismo destino, incluso si aún se está conectando o esperando la autenticación. Los terminales que abras manualmente y las conexiones de otras ejecuciones se mantienen separados. Puedes desconectarte desde el terminal. Si cambia la configuración del destino o del servidor de salto, vuelve a vincular la conexión.

### 9. El tablero de Multica muestra los requisitos y permite revisar el contenido y los adjuntos antes del envío

En «Requisitos», cada tarjeta corresponde a un requisito de Multica y aparece en la columna que indica su estado actual. Desde una tarjeta en curso puedes volver a la conversación vinculada. En los requisitos completados que admitan una nueva ejecución, haz clic en «Reejecutar».

1. Haz clic en «Ejecutar» para ver las instrucciones de la asignación y el contenido original de la tarea en dos secciones separadas. Puedes editar ambas.
2. En los adjuntos que no necesites, elige «Omitir en esta ejecución». Puedes deshacer la selección en cualquier momento antes del envío.
3. Comprueba el directorio de trabajo y el modo de ejecución. La tarea solo se acepta y se inicia cuando haces clic en «Enviar».

![Ejemplo del tablero de requisitos de Multica con la opción «Reejecutar» en la tarjeta de un requisito completado](assets/multica-board.png)

> [!IMPORTANT]
> Las tareas remotas sincronizan los registros de ejecución con Multica. Esto incluye tus mensajes y preguntas de seguimiento, las respuestas del Agent, las llamadas a herramientas y los datos de uso disponibles. Revisa el contenido antes de enviar.

En «Sincronizar SKILL remotos», busca por nombre o descripción, consulta la vista previa antes de seleccionar los elementos y sigue el progreso de cada uno o cancela la sincronización. Si el servidor de Multica al que te conectas admite paquetes con roles incluidos, también puedes instalar los roles que falten junto con el flujo de trabajo.

### 10. Comprueba el progreso tras una interrupción y repara el registro de la sesión

Al volver a abrir una conversación, si la aplicación confirma que el proceso del Agent terminó de forma inesperada, el turno que seguía en curso aparece como interrumpido. Si la aplicación se cerró mientras editabas o enviabas un mensaje en cola, al volver comprueba la entrega. Los mensajes recibidos salen de la cola, los pendientes permanecen en ella y el envío automático se pausa.

1. Si el historial está dañado, aún puedes consultar los mensajes verificados en modo de solo lectura. Haz clic en «Revisar registro de sesión». Si es posible repararlo, comprueba cuántos registros se conservarán y la hora del último registro verificado.
2. «Guardar copia y reparar» solo está disponible si los registros están intactos salvo por una secuencia de bytes de valor cero al final del archivo. La aplicación guarda una copia completa del original, elimina esos bytes y comprueba si puedes volver a enviar mensajes.

![Ejemplo de reparación con la cantidad de registros que se conservarán y la hora del último registro verificado](assets/session-log-repair.png)

Reparar solo el registro desde «Revisar tramas sin procesar» mantiene el historial de la conversación y los permisos de envío.

> [!WARNING]
> La última acción podría haberse aplicado aunque falte el resultado en el registro. Revisa el espacio de trabajo antes de continuar. La reparación no reenvía mensajes ni vuelve a ejecutar herramientas de forma automática.

## Mejoras de experiencia

### 1. Encuentra conversaciones y edita respuestas largas con más facilidad

- En la barra lateral, haz clic con el botón derecho en una conversación Direct ya leída que tenga al menos una respuesta del asistente y elige «Marcar como no leída». El estado de ejecución coincide en las conversaciones fijadas, los espacios de trabajo y las conversaciones recientes.
- Al responder a una pregunta del Agent en el campo de texto libre, usa `Shift + Enter` para insertar un salto de línea y `Enter` para enviar. La página de inicio y la página de la conversación recuerdan por separado la altura que has ajustado manualmente para el campo de mensaje.
- El menú `/` carga por separado los comandos del Agent y las Skills locales. Puedes elegir una Skill disponible mientras esperas a que lleguen los comandos.

### 2. Las nuevas conversaciones usan el modelo predeterminado y es más fácil distinguir los modelos por su origen

- Las nuevas conversaciones normales en modo Direct dan prioridad al Agent y al modelo que elegiste en la configuración inicial. Guardar una plantilla de flujo de trabajo compartida conserva los valores predeterminados del proyecto. Para cambiarlos, haz clic en «Usar por defecto en los nuevos chats de un proyecto…».
- DeepSeek Harness puede leer los modelos de las configuraciones de Desktop y Web. Los modelos con el mismo nombre se distinguen por su origen. Si el Agent rechaza el cambio, se restauran el modelo y las opciones que ya se habían confirmado.
- Los iconos de los Agents integrados mantienen los colores de sus marcas. En el catálogo, CodeBuddy CLI aparece como CodeBuddy Code. Los Plugins de WorkBuddy para escritorio pueden aportar materiales para generar flujos de trabajo.
- La aplicación comprueba los Agents cuando hace falta, sin repetir la comprobación al cambiar de proyecto o permanecer inactiva. Puedes repetirla manualmente después de cambiar los ajustes. Las opciones de modelo y permisos reflejan la configuración y el directorio de trabajo actuales.
- Se ha corregido un problema en Linux y macOS que podía dividir los argumentos de inicio guardados que contenían espacios e impedir que se iniciara el Agent.
- En la versión para intranet, si no se puede crear o restaurar una conversación porque el servicio MCP opcional de grafo de código integrado no se inició, la aplicación vuelve a intentarlo una vez sin ese servicio siempre que pueda evitar mensajes duplicados. Este reintento automático no se aplica a la sincronización del historial externo.

### 3. Vincula conversaciones anteriores a tus comentarios

En las versiones que admiten el envío de comentarios, puedes vincular directamente la conversación actual o filtrar por espacio de trabajo, buscar por título o ID de tarea y cargar conversaciones anteriores para elegir cuál vincular.

Puedes enviar comentarios sobre una conversación con dependencias sensibles del flujo de trabajo, pero no puedes adjuntar el archivo de la conversación.

### 4. Guías de instalación y actualizaciones de la aplicación de escritorio

- En la configuración inicial de la versión para intranet, «Documentación» abre la misma guía interna para Git y Node.js, con instrucciones y paquetes de instalación.
- Si la instalación no se inicia, la aplicación conserva el paquete de actualización válido para volver a intentarlo al salir normalmente o reiniciar de forma manual. Cada paquete genera como máximo una solicitud automática de reinicio.
