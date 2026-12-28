import { useEffect, useState } from 'react';
import { FileText, TriangleAlert } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { showArtifact, showConversationAttachment, showConversationMessageAttachment, readLocalDeliveryFile } from '@/api';
import { imageMimeTypeFromContent, imageSrcFromContent, isBinaryContent } from '@/lib/asset-preview';
import type { ContentVm } from '@/types';
import { Button } from '@/components/ui/button';
import type { ConversationAssetWorkspaceResource } from '../right-workspace-context';
import { ReadonlyTextWorkspaceViewer } from './ReadonlyTextWorkspaceViewer';
import { WorkspaceImageCanvas } from './WorkspaceImageCanvas';

export type DeliveryPreviewResource = Pick<Extract<ConversationAssetWorkspaceResource, { assetKind: 'remote-delivery-file' }>,
  'assetKind' | 'delivery' | 'name' | 'key'>;
type AssetResource = ConversationAssetWorkspaceResource | DeliveryPreviewResource;

/** An attempt directory asset reads through its show command; a delivery file through its local copy. */
function readAsset(resource: AssetResource): Promise<ContentVm> {
  if (resource.assetKind === 'remote-delivery-file') return readLocalDeliveryFile(resource.delivery);
  const { locator } = resource;
  return resource.assetKind === 'artifact'
    ? showArtifact(locator.projectId, locator.taskId, locator.runId, locator.roundId, locator.nodeId, locator.attemptId, resource.name, locator.outerNodeId, locator.outerAttemptId)
    : resource.assetKind === 'input-attachment'
      ? showConversationAttachment(locator.projectId, locator.taskId, resource.name)
      : showConversationMessageAttachment(locator.projectId, locator.taskId, locator.runId, locator.roundId, locator.nodeId, locator.attemptId, resource.name, resource.path ?? '', locator.outerNodeId, locator.outerAttemptId);
}

export function ConversationAssetWorkspacePanel({ resource }: { resource: AssetResource }) {
  const { t } = useTranslation();
  const [content, setContent] = useState<ContentVm | null>(null);
  const [failed, setFailed] = useState(false);
  // A delivery file's local copy can be busy for a moment; a retry reads the same resource again.
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    let cancelled = false;
    setContent(null);
    setFailed(false);
    void readAsset(resource)
      .then((next) => { if (!cancelled) setContent(next); })
      .catch(() => { if (!cancelled) setFailed(true); });
    return () => { cancelled = true; };
  }, [resource, attempt]);

  const imageSrc = imageSrcFromContent(content);
  const imageMime = imageMimeTypeFromContent(content);

  if (failed) {
    return <div role="alert" className="flex min-h-0 flex-1 flex-col items-center justify-center gap-2 px-6 text-sm text-destructive">
      <span className="flex items-center gap-2"><TriangleAlert className="size-4" />{t('turnFiles.assetLoadFailed')}</span>
      {resource.assetKind === 'remote-delivery-file'
        && <Button type="button" size="sm" variant="outline" data-testid="conversation-asset-retry" onClick={() => setAttempt(value => value + 1)}>{t('common.retry')}</Button>}
    </div>;
  }
  if (!content) {
    return <div className="flex min-h-0 flex-1 items-center justify-center text-sm text-muted-foreground">{t('turnFiles.loading')}</div>;
  }
  return (
    <section className="flex min-h-0 flex-1 flex-col" data-conversation-asset-workspace={resource.assetKind}>
      <header className="flex h-9 shrink-0 items-center gap-2 border-b border-border/60 px-3 text-xs">
        <FileText className="size-3.5 text-foreground" />
        <span className="min-w-0 flex-1 truncate font-mono">{content.title || resource.name}</span>
        <span className="text-muted-foreground">{content.kind}</span>
      </header>
      <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
        {imageSrc ? (
          <WorkspaceImageCanvas
            src={imageSrc}
            alt={resource.name}
            imageActionAsset={{
              name: resource.name,
              mime: imageMime ?? 'application/octet-stream',
              previewUrl: imageSrc,
            }}
          />
        ) : isBinaryContent(content) ? (
          <div className="flex min-h-0 flex-1 items-center justify-center gap-2 px-6 text-sm text-muted-foreground">
            <TriangleAlert className="size-4" />
            {t('workspace.filesPanel.attachmentPreviewUnavailable')}
          </div>
        ) : (
          <ReadonlyTextWorkspaceViewer
            documentKey={resource.key}
            name={resource.name}
            value={content.content}
            quoteLabel={content.title || resource.name}
          />
        )}
      </div>
    </section>
  );
}
