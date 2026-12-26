import type {
  RemoteBoardTaskVm, RemoteDeliveryOutcomeVm, RemoteQueueLocator, RemoteQueuePreviewVm, RemoteTaskGroupVm,
} from '@/types';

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

/** What the user still has to do about a delivery, in the order the entries are offered. */
export type DeliveryNoticeAction = 'edit' | 'review';

/** A delivery still needs the user when a draft waits to be submitted, or a submission
 * did not get accepted. Accepted and in-progress submissions need nobody. */
export function deliveryNoticeActions(delivery: RemoteDeliveryOutcomeVm): DeliveryNoticeAction[] {
  const { state } = delivery.submission;
  if (state === 'sending' || state === 'accepted') return [];
  if (state === 'failed') return ['edit', 'review'];
  if (state === 'unknown') return ['review'];
  // An unsubmitted delivery: a missing draft has nothing to review, the editor writes it.
  if (delivery.missingResult) return ['edit'];
  return delivery.conclusion === null ? [] : ['edit', 'review'];
}

/** The message shown for a delivery that needs the user. */
export function deliveryNoticeTextKey(delivery: RemoteDeliveryOutcomeVm): string {
  const { state } = delivery.submission;
  if (state === 'failed') return 'remote.queue.resultFailed';
  if (state === 'unknown') return 'remote.queue.resultUnknown';
  return delivery.missingResult ? 'remote.queue.resultMissing' : 'remote.queue.resultDraft';
}
