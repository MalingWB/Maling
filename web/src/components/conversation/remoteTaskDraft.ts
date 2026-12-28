import type { TFunction } from 'i18next';
import type {
  RemoteBoardTaskVm, RemoteDeliveryOutcomeVm, RemoteQueueLocator, RemoteQueuePreviewVm, RemoteTaskGroupVm,
} from '@/types';

/** The board source may supply the issue key or ID in place of an absent title. */
export function remoteIssueTitle(group: RemoteTaskGroupVm) {
  const title = group.issueTitle.trim();
  return title === group.issueId || title === group.issueKey ? '' : title;
}

/** A display name is never evidence that a task can be executed. */
export function remoteTaskName(t: TFunction, task: RemoteBoardTaskVm, issueTitle: string) {
  const node = task.nodeName.trim();
  if (task.isNodeTask !== false && node) return node;
  const title = task.taskTitle?.trim();
  if (title && title !== task.remoteTaskId) return title;
  return task.isNodeTask ? t('workflowEditor.unnamedNode') : issueTitle || t('remote.board.plainTask');
}

/** A task the user chose to execute, with what the board knows about it. */
export interface RemoteTaskExecuteTarget {
  preview: RemoteQueuePreviewVm;
  group: RemoteTaskGroupVm;
  task: RemoteBoardTaskVm;
}

/** What the start command claims: the identity of the task the user previewed. */
export function remoteTaskLocator(preview: RemoteQueuePreviewVm): RemoteQueueLocator {
  const { workspaceId, bindingGeneration, runtimeId, registrationId, remoteTaskId } = preview;
  return { workspaceId, bindingGeneration, runtimeId, registrationId, remoteTaskId };
}

/** The text the home composer starts from: the requirement, its handoff note, then a labelled
 * place for the user's own additions. Every part of it can be edited before sending. */
export function remoteTaskDraftText(
  supplementLabel: string,
  preview: Pick<RemoteQueuePreviewVm, 'goal' | 'content' | 'handoff'>,
): string {
  return [preview.goal, preview.content, preview.handoff, supplementLabel]
    .filter(part => part && part.trim())
    .join('\n\n');
}

/** The tag above the composer text: the requirement, the node and the round. */
export function remoteTaskDraftTitle(
  formatRound: (round: number) => string,
  group: RemoteTaskGroupVm,
  task: RemoteBoardTaskVm,
): string {
  return [group.issueKey ?? group.issueId, task.nodeName, task.round > 0 ? formatRound(task.round) : '']
    .filter(Boolean)
    .join(' · ');
}

export function deliveryNoticeTextKey(delivery: RemoteDeliveryOutcomeVm): string {
  const { state } = delivery.submission;
  if (state === 'accepted' || state === 'sending') return `remote.pending.state.${state}`;
  if (state === 'failed' || state === 'unknown') return 'remote.queue.resultUnknown';
  return delivery.missingResult ? 'remote.queue.resultMissing' : 'remote.queue.resultDraft';
}
