## New and updated features

### 1. Turn a conversation into a reusable workflow

If you review code, run regression tests and summarize the results before every release, you can now save that process and reuse it.

In a regular Direct conversation, click “Generate workflow” in the title bar. To reuse a specific answer, click “Generate workflow from this reply” under a completed assistant reply. This includes the reply, its question and any necessary context from the original request. Later messages are excluded. Use this second option in workflow and AUTO conversations.

![Generate workflow in Direct and Generate workflow from this reply below an assistant answer](assets/workflow-from-chat.png)

You can also open “Roles · Skills · Connectors” in the sidebar. Select roles, Skills and plugins across tabs, review the list and click “Generate workflow”. You can edit existing templates in a conversation. Save changes to a built-in template under a new name.

![The selected materials list with the built-in review and testing roles](assets/workflow-materials.png)

In the Plugins tab, select an entire plugin or open its details to filter individual items by name, description or type. After selecting the whole plugin, uncheck anything you want to exclude. Filtering alone leaves hidden items selected. You can select up to 32 items, with each whole plugin counting as one.

![Plugin details with two Skills and one Agent selected and the release command excluded](assets/plugin-selection.png)

### 2. Review the plan and materials before generating a workflow

1. Add your requirements to the prefilled draft, select an Agent and send it. Check the plan and proposed steps in “Workflow preview”.
2. Under “Decisions”, accept a recommendation or click “Custom answer” to bring that question into the composer. Your existing draft stays intact. Write your answer and send it when ready. When you accept recommendations individually or in a batch, the questions move to “Decided” and stay there when you reopen the draft.
3. If “Materials and tools” lists items for review, confirm how to handle each one. Choosing “Incorporate into node logic” sends that resource’s contents to the model during generation. Once all decisions are resolved, click “Confirm and generate”.
4. Check the generated steps and how they handle failures, then click “Save as workflow”. Revisit the conversation and trial runs in “Workflow generation history”.

![Answering a question and reviewing which step will use the report template and why](assets/workflow-review.png)

The Agent generates workflows in a separate directory without automatically reading project instructions for Agents or loading MCP services. You can still reference project files with `@` or add a Skill. Trial runs and regular runs still use your project.

> [!IMPORTANT]
> Generating a workflow grants no execution permissions. If a node must run a CLI, script or MCP tool, save the workflow, then review and authorize the operation under “Execution Dependencies”. You can revoke permission at any time. It expires when you quit the app. Recheck resources and permissions when reusing a template in another project.

### 3. Run branches in parallel and try the first steps after saving

Choose “Add parallel branches” in the workflow editor to run code review and regression tests at the same time, then summarize the results. Each branch runs in its own Git worktree. Start the parallel group with a clean main working tree.

Select a success or failure path in the read-only workflow graph to see its condition and destination. When configuring a failure path, you can distinguish between retrying the current node and rerunning the entire parallel group.

> [!IMPORTANT]
> **A trial run creates a real task**
> If the workflow starts with a single step, the trial runs only that step. If it starts with a parallel group, the trial runs every branch in that group and stops where they rejoin, before the summary step.

![Workflow preview with parallel review and regression branches, a summary step and the option to try the first parallel group](assets/workflow-parallel.png)

### 4. Reference files anywhere, choose a role for the conversation and add Skills per message

- **Reference files.** Type `@` anywhere in a new message or follow-up to search workspace files. Selecting a file keeps the surrounding text intact and returns the cursor to where you typed the mention.
- **Choose a role.** Type `@` at the start of a Direct message to select a role for this and subsequent messages. Click its name to switch roles or hover and click × to remove it.
- **Add Skills.** Use “+ → Add skill” to insert a local Skill at the cursor. You can combine several different Skills in one message. Select them again to use them in the next message. Typing `/` at the start still opens Agent commands and Skills.

![Searching for files with @src in a draft that already includes code-review](assets/composer-file-search.png)

![The composer with main.rs, the code-review Skill and the review role selected](assets/composer-role-skill.png)

### 5. Switch panels from the right toolbar or open them in separate windows

The right toolbar stays visible when you collapse the panel. Click the folder to switch between the file tree, file versions, attachments and Git diffs. Right-click it to jump to an open file. The workflow view, editor and AUTO settings share an icon that returns you to the last tab you used.

![File version, attachment and Git diff tabs under the folder icon](assets/workspace-tabs.png)

You can open the workspace, file editor, Source Control, run directory and browser in separate windows. Click “Return to main window” to bring a panel back. Fixed an issue that could leave the current page blank when moving the browser out of or back into the main window across displays with different scaling settings.

When reviewing file changes in a conversation, select lines in a read-only Diff to copy them or quote them in the conversation. To discard changes to one file, right-click it under “Source Control → Changes” and select “Discard changes”.

> [!CAUTION]
> **Discarding changes cannot be undone**
> Confirming restores both the staged and working copies of the file to `HEAD`. Newly added files are deleted. Check the path and save anything you need first.

![The right toolbar and the Discard changes action for a single file in Source Control](assets/workspace-git.png)

To identify commits made through the app, enable “Mark Git commits made through Maling” under Settings → Source Control. It’s off by default. When enabled, Source Control previews the commit message with the `Submitted-via: Maling` trailer before you commit. New desktop tasks ask the Agent to add the same trailer. Existing tasks keep their original setting.

![The Git commit marker setting, off by default](assets/git-commit-marker.png)

### 6. Edit Markdown and preview spreadsheets and documents in the workspace

Open a Markdown file and choose “Edit” at the top right. Use the toolbar to format headings, add task lists or insert tables. Click the arrow next to “Edit” to switch to “Preview” or “Source”. The app remembers your last choice for each file extension.

![Editing a release checklist with the Edit, Preview and Source menu open](assets/markdown-editor.png)

> [!NOTE]
> Switch to “Source” to edit files larger than 1 MiB or files with syntax the rich text editor can’t preserve.

Browse CSV, TSV and XLSX files in batches or jump to a row. You can also switch sheets in XLSX workbooks. Spreadsheets, PDFs and DOCX files open in read-only previews. In PDFs, jump to a page, zoom or fit the page to the window width.

![A regression test workbook with sheet tabs and controls to load more rows or jump to a row](assets/workbook-preview.png)

When you open HTML from the file tree, you can switch between source and preview. The preview runs no scripts and loads no network resources. Click the globe icon to open the full page in the built-in browser.

### 7. Open files in your preferred editor and organize the project in the file tree

Right-click a file, file tab, line number in the editor or file link in a conversation and choose an application under “Open with”. The last app you used comes first. If you right-click a line number or a link that includes one, supported editors jump directly to that line.

In “Settings → General → External applications”, reorder or hide apps, or select a local executable to add a custom app.

![External application settings showing editor order and visibility controls](assets/external-apps.png)

- Cut or copy files and folders, then paste them into a destination folder in the same workspace. Press `Ctrl+Z` to undo a move or copy. Right-click a folder to open a terminal there or limit filename searches to that folder.
- Right-click a tab to pin a file. Pinned tabs stay open when you close other tabs or tabs to the right. Right-click a line number to copy the path with that number.
- The editor and conversation code blocks now use the same theme colors for syntax highlighting. The editor also shows indentation guides and colors brackets by nesting level.

### 8. Open a terminal beside your conversation and quote errors directly

Click “Terminal & Remote Connections” on the right to open a local terminal. Regular conversations in the same project can share the main workspace terminal. Each worktree keeps its own sessions. To ask about an error, select the relevant output, right-click and choose “Quote to conversation”, then add your question for the Agent.

When you switch workspaces or worktrees, you see only the terminals and authentication prompts for that workspace or worktree. Switching back restores the last selected tab.

Open the entire terminal panel in a separate window to create or switch sessions there. Closing or returning the window keeps the processes running and restores your latest selection in the main window. Only one window can control a session at a time. Wait for connection and authentication to finish before moving the panel between windows. Return the panel to the main window to quote output in the conversation.

![Selected output from a failed test and the Quote to conversation option in the local terminal](assets/terminal-quote.png)

> [!NOTE]
> Direct SSH connections and connections through a jump host are available only in controlled test environments in the intranet edition. Manage them under “More → Connections” or create and select one with “+ → Attach connection” in the composer. Saving a configuration does not connect automatically.
>
> During a single task run, the Agent reuses its SSH connection to the same target, even while connecting or waiting for authentication. Terminals you open manually and connections from other runs stay separate. You can disconnect in the terminal. If the target or jump host settings change, attach the connection again.

### 9. Review Multica issues on the board and edit task details and attachments before sending

Each card in “Requirements” represents one Multica issue. Its column reflects the issue's status. Open the linked conversation from an in-progress card or choose “Re-run” on an eligible completed issue.

1. Click “Run” to review the assignment instructions and original task description separately. You can edit both.
2. Skip any attachment for this run and undo that choice any time before sending.
3. Check the working directory and run mode. The task is claimed and started only when you click “Send”.

![Example Multica board with Re-run available on a completed issue](assets/multica-board.png)

> [!IMPORTANT]
> Remote tasks sync execution records to Multica, including your input and follow-ups, Agent replies, tool calls and available usage data. Review the content before sending.

In “Sync remote SKILLs”, search by name or description, preview items before selecting them, track individual progress or cancel the sync. If your Multica server supports bundled roles, installing a workflow can also add missing roles.

### 10. Check progress after an interruption and repair a damaged session log

When you reopen a conversation, a turn stuck in “Processing” is marked as interrupted if the app confirms that the Agent process exited unexpectedly. If the app closed while you were editing or sending a queued message, it checks delivery on return. Messages already received leave the queue, undelivered messages stay queued, and automatic sending pauses.

1. If the history is damaged, you can still read verified messages in read-only mode. Click “Check session log”. If repair is available, review how many records can be kept and when the last verified record was written.
2. “Back up and repair” is available only when the records are intact apart from a run of zero bytes at the end of the file. The app saves a complete backup, removes those bytes and checks whether you can send messages again.

![Example repair dialog showing the number of records to keep and the time of the last verified record](assets/session-log-repair.png)

Repairing only the raw frame log via “Check raw frames” leaves conversation history and sending permissions unchanged.

> [!WARNING]
> The last action may have taken effect even if its result is missing from the log. Check the workspace before continuing. Repair never automatically resends messages or reruns tools.

## Improvements

### 1. Find conversations and edit longer answers more easily

- In the sidebar, right-click a Direct conversation whose latest assistant reply you’ve already read and choose “Mark as unread”. Run status stays consistent across pinned items, workspaces and recent conversations.
- When answering an Agent's question in a free-text field, use `Shift + Enter` for a new line and `Enter` to submit. The home and conversation pages remember their composer heights separately.
- The `/` menu loads Agent commands and local Skills separately. You can select an available Skill while waiting for Agent commands.

### 2. Start with your preferred model and tell models with the same name apart

- New regular Direct conversations use the Agent and model selected during onboarding by default. Saving a shared workflow template leaves project defaults unchanged. Use “Set as a project’s default for new chats…” to change them separately.
- DeepSeek Harness can now read models from Desktop and Web profiles. Models with the same name are distinguished by source. If an Agent declines a switch, the last confirmed model and its options are restored.
- Built-in Agent icons retain their brand colors. The catalog lists the CodeBuddy CLI as CodeBuddy Code. WorkBuddy desktop plugins can supply materials for generating workflows.
- Agent checks run on demand. Switching projects or leaving the app idle no longer triggers repeated checks. You can run a check manually after changing settings. Model and permission options reflect the current configuration and working directory.
- Fixed a Linux and macOS issue where saved Agent launch arguments containing spaces could be split, preventing the Agent from starting.
- In the intranet edition, if the optional built-in code graph MCP service fails to start when creating or restoring a conversation, the app retries once without that service when it can rule out duplicate messages. This retry does not apply to external history sync.

### 3. Link older conversations to feedback

In editions that support feedback, you can link the current conversation directly, filter by workspace, search by title or task ID and load older conversations before choosing one.

You can send feedback about a session with sensitive workflow dependencies, but you can’t attach its archive.

### 4. Installation guides and desktop updates

- During setup in the intranet edition, both Git and Node.js link to the same internal guide under “Documentation”, with instructions and installation packages.
- If installation fails to start, the app keeps a valid update package for another attempt on normal exit or manual restart. Each package triggers at most one automatic restart request.
