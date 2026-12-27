/** @vitest-environment jsdom */

import React, { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type { ConversationAssetWorkspaceResource } from '@/components/workspace/right-workspace-context';
import i18n from '@/i18n';

const api = vi.hoisted(() => ({
  showArtifact: vi.fn(),
  showConversationAttachment: vi.fn(),
  showConversationMessageAttachment: vi.fn(),
  readLocalDeliveryFile: vi.fn(),
}));

vi.mock('@/api', () => api);

vi.mock('@/components/workspace/files/ReadonlyTextWorkspaceViewer', () => ({
  ReadonlyTextWorkspaceViewer: (props: { documentKey: string; name: string; value: string }) => (
    <div data-testid="readonly-text-workspace" data-name={props.name}>{props.value}</div>
  ),
}));

vi.mock('@/components/workspace/files/WorkspaceImageCanvas', () => ({
  WorkspaceImageCanvas: (props: {
    imageActionAsset?: { name: string; mime: string; previewUrl?: string };
  }) => (
    <div
      data-testid="workspace-image"
      data-action-name={props.imageActionAsset?.name}
      data-action-mime={props.imageActionAsset?.mime}
      data-action-preview-url={props.imageActionAsset?.previewUrl}
    />
  ),
}));

import { ConversationAssetWorkspacePanel } from '@/components/workspace/files/ConversationAssetWorkspacePanel';

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

const resource: ConversationAssetWorkspaceResource = {
  kind: 'conversation-asset',
  key: 'conversation-asset:message:notes',
  scopeKey: 'conversation:project-1:task-1:run-1',
  title: 'notes.md',
  attention: false,
  locator: {
    projectId: 'project-1',
    taskId: 'task-1',
    runId: 'run-1',
    roundId: 'round-1',
    nodeId: 'node-1',
    attemptId: 'attempt-1',
    branchId: 'branch-1',
  },
  assetKind: 'message-attachment',
  name: 'notes.md',
  path: 'user-inputs/notes.md',
};

describe('conversation asset workspace panel', () => {
  it('reads a source-bound artifact and ignores the previous artifact response after switching', async () => {
    let resolveOld!: (content: { title: string; kind: string; content: string; metadata: object }) => void;
    api.showArtifact.mockImplementationOnce(() => new Promise((resolve) => { resolveOld = resolve; }));
    api.showArtifact.mockResolvedValueOnce({ title: 'report.md', kind: 'artifact', content: 'New source', metadata: {} });
    const artifact: ConversationAssetWorkspaceResource = {
      ...resource, key: 'artifact:old', assetKind: 'artifact', name: 'report.md',
      locator: { ...resource.locator, outerNodeId: 'dynamic-node', outerAttemptId: 'dynamic-attempt' },
    };
    const container = document.createElement('div'); document.body.append(container);
    const root = createRoot(container);
    try {
      await act(async () => root.render(<ConversationAssetWorkspacePanel resource={artifact} />));
      expect(container.textContent).toContain(i18n.t('turnFiles.loading'));
      expect(api.showArtifact).toHaveBeenCalledWith('project-1', 'task-1', 'run-1', 'round-1', 'node-1', 'attempt-1', 'report.md', 'dynamic-node', 'dynamic-attempt');
      await act(async () => root.render(<ConversationAssetWorkspacePanel resource={{ ...artifact, key: 'artifact:new', locator: { ...artifact.locator, attemptId: 'attempt-2' } }} />));
      expect(container.textContent).toContain('New source');
      await act(async () => resolveOld({ title: 'report.md', kind: 'artifact', content: 'Old source', metadata: {} }));
      expect(container.textContent).toContain('New source');
      expect(container.textContent).not.toContain('Old source');
    } finally { await act(async () => root.unmount()); }
  });
  afterEach(() => {
    vi.clearAllMocks();
    document.body.replaceChildren();
  });

  it('loads a message text attachment in the right workspace shared viewer', async () => {
    api.showConversationMessageAttachment.mockResolvedValue({
      title: 'notes.md',
      kind: 'message-attachment',
      content: '# Sent attachment',
      metadata: {},
    });
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);

    try {
      await act(async () => {
        root.render(<ConversationAssetWorkspacePanel resource={resource} />);
      });

      expect(api.showConversationMessageAttachment).toHaveBeenCalledWith(
        'project-1',
        'task-1',
        'run-1',
        'round-1',
        'node-1',
        'attempt-1',
        'notes.md',
        'user-inputs/notes.md',
        undefined,
        undefined,
      );
      const viewer = container.querySelector<HTMLElement>('[data-testid="readonly-text-workspace"]');
      expect(viewer?.dataset.name).toBe('notes.md');
      expect(viewer?.textContent).toBe('# Sent attachment');
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('shows a sent binary attachment as not previewable instead of text', async () => {
    api.showConversationMessageAttachment.mockResolvedValue({
      title: 'tool.exe',
      kind: 'message-attachment',
      content: '',
      metadata: { mimeType: 'application/octet-stream', isImage: false, encoding: 'binary' },
    });
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);

    try {
      await act(async () => {
        root.render(<ConversationAssetWorkspacePanel resource={{ ...resource, name: 'tool.exe', path: 'user-inputs/tool.exe' }} />);
      });

      expect(container.querySelector('[data-testid="readonly-text-workspace"]')).toBeNull();
      expect(container.textContent).toContain(i18n.t('workspace.filesPanel.attachmentPreviewUnavailable'));
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('passes the loaded conversation image to the shared image action surface', async () => {
    api.showConversationMessageAttachment.mockResolvedValue({
      title: 'image.png',
      kind: 'message-attachment',
      content: 'data:image/png;base64,AQIDBA==',
      metadata: { mimeType: 'image/png' },
    });
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);

    try {
      await act(async () => {
        root.render(
          <ConversationAssetWorkspacePanel
            resource={{
              ...resource,
              key: 'conversation-asset:message:image',
              title: 'image.png',
              name: 'image.png',
              path: 'user-inputs/image.png',
            }}
          />,
        );
      });

      const image = container.querySelector<HTMLElement>('[data-testid="workspace-image"]');
      expect(image?.dataset.actionName).toBe('image.png');
      expect(image?.dataset.actionMime).toBe('image/png');
      expect(image?.dataset.actionPreviewUrl).toBe('data:image/png;base64,AQIDBA==');
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('reloads a task input image from the persisted file after the panel is remounted', async () => {
    const content = {
      title: 'image.png',
      kind: 'input-attachment',
      content: 'data:image/png;base64,AQIDBA==',
      metadata: { mimeType: 'image/png' },
    };
    api.showConversationAttachment.mockResolvedValue(content);
    const inputResource: ConversationAssetWorkspaceResource = {
      ...resource,
      key: 'conversation-asset:input-attachment:project-1:task-1:task-inputs/image.png',
      title: 'image.png',
      assetKind: 'input-attachment',
      name: 'image.png',
      path: 'task-inputs/image.png',
    };
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);

    try {
      await act(async () => {
        root.render(<ConversationAssetWorkspacePanel resource={inputResource} />);
      });
      await act(async () => root.render(<div />));
      await act(async () => {
        root.render(<ConversationAssetWorkspacePanel resource={inputResource} />);
      });

      expect(api.showConversationAttachment).toHaveBeenCalledTimes(2);
      expect(api.showConversationAttachment).toHaveBeenNthCalledWith(2, 'project-1', 'task-1', 'image.png');
      expect(api.showConversationMessageAttachment).not.toHaveBeenCalled();
      const image = container.querySelector<HTMLElement>('[data-testid="workspace-image"]');
      expect(image?.dataset.actionPreviewUrl).toBe(content.content);
      expect(image?.dataset.actionPreviewUrl).not.toContain('blob:');
    } finally {
      await act(async () => root.unmount());
    }
  });
});

describe('remote delivery file in the conversation asset workspace panel', () => {
  const delivery = {
    locator: { workspaceId: 'ws-1', bindingGeneration: 3, runtimeId: 'rt-1', registrationId: 'reg-1', remoteTaskId: 'remote-1' },
    revision: 5, field: 'report',
  };
  const deliveryResource: ConversationAssetWorkspaceResource = {
    kind: 'conversation-asset', assetKind: 'remote-delivery-file',
    key: 'conversation-asset:remote-delivery-file:ws-1:3:rt-1:reg-1:remote-1:report',
    scopeKey: 'conversation:project-1:task-1:run-1', title: 'report.md', attention: false, name: 'report.md', path: null, delivery,
  };
  const text = { title: 'report.md', kind: 'remote-delivery-file', content: '# Delivery report', metadata: { encoding: 'text', mimeType: 'text/markdown', size: 17 } };

  async function mount(node: React.ReactElement) {
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    await act(async () => { root.render(node); });
    return { container, unmount: () => act(async () => root.unmount()) };
  }

  afterEach(() => {
    vi.clearAllMocks();
    document.body.replaceChildren();
  });

  it('reads the local copy through its delivery locator and shows the text in the shared viewer', async () => {
    api.readLocalDeliveryFile.mockResolvedValue(text);
    const { container, unmount } = await mount(<ConversationAssetWorkspacePanel resource={deliveryResource} />);
    try {
      expect(container.querySelector('[data-conversation-asset-workspace]')?.getAttribute('data-conversation-asset-workspace')).toBe('remote-delivery-file');
      expect(api.readLocalDeliveryFile).toHaveBeenCalledExactlyOnceWith({ locator: delivery.locator, revision: 5, field: 'report' });
      expect(api.showArtifact).not.toHaveBeenCalled();
      expect(api.showConversationAttachment).not.toHaveBeenCalled();
      expect(api.showConversationMessageAttachment).not.toHaveBeenCalled();
      const viewer = container.querySelector<HTMLElement>('[data-testid="readonly-text-workspace"]');
      expect(viewer?.dataset.name).toBe('report.md');
      expect(viewer?.textContent).toBe('# Delivery report');
      expect(container.textContent).toContain('report.md');
    } finally { await unmount(); }
  });

  it('shows a remote delivery image on the shared image surface', async () => {
    api.readLocalDeliveryFile.mockResolvedValue({
      title: 'evidence.png', kind: 'remote-delivery-file', content: 'data:image/png;base64,AQIDBA==',
      metadata: { encoding: 'binary', mimeType: 'image/png', size: 3 },
    });
    const { container, unmount } = await mount(<ConversationAssetWorkspacePanel resource={{ ...deliveryResource, key: `${deliveryResource.key}:png`, title: 'evidence.png', name: 'evidence.png', delivery: { ...delivery, field: 'evidence' } }} />);
    try {
      expect(api.readLocalDeliveryFile).toHaveBeenCalledExactlyOnceWith({ locator: delivery.locator, revision: 5, field: 'evidence' });
      const image = container.querySelector<HTMLElement>('[data-testid="workspace-image"]');
      expect(image?.dataset.actionName).toBe('evidence.png');
      expect(image?.dataset.actionMime).toBe('image/png');
      expect(image?.dataset.actionPreviewUrl).toBe('data:image/png;base64,AQIDBA==');
      expect(container.querySelector('[data-testid="readonly-text-workspace"]')).toBeNull();
    } finally { await unmount(); }
  });

  it('shows a remote delivery file that cannot be previewed as not previewable instead of as text', async () => {
    api.readLocalDeliveryFile.mockResolvedValue({
      title: 'archive.zip', kind: 'remote-delivery-file', content: '',
      metadata: { encoding: 'binary', mimeType: 'application/zip', size: 2048 },
    });
    const { container, unmount } = await mount(<ConversationAssetWorkspacePanel resource={{ ...deliveryResource, title: 'archive.zip', name: 'archive.zip' }} />);
    try {
      expect(container.querySelector('[data-testid="readonly-text-workspace"]')).toBeNull();
      expect(container.querySelector('[data-testid="workspace-image"]')).toBeNull();
      expect(container.textContent).toContain(i18n.t('workspace.filesPanel.attachmentPreviewUnavailable'));
      expect(container.textContent).toContain('archive.zip');
      expect(container.textContent).not.toContain(i18n.t('turnFiles.assetLoadFailed'));
    } finally { await unmount(); }
  });

  it('shows a recoverable failure when the local copy cannot be read, and a retry reads the same request again', async () => {
    api.readLocalDeliveryFile.mockRejectedValueOnce({ code: 'delivery.not_found', params: {} }).mockResolvedValueOnce(text);
    const { container, unmount } = await mount(<ConversationAssetWorkspacePanel resource={deliveryResource} />);
    try {
      expect(container.querySelector('[role="alert"]')?.textContent).toContain(i18n.t('turnFiles.assetLoadFailed'));
      expect(container.querySelector('[data-testid="readonly-text-workspace"]')).toBeNull();
      await act(async () => container.querySelector<HTMLButtonElement>('[data-testid="conversation-asset-retry"]')!.click());
      expect(api.readLocalDeliveryFile).toHaveBeenCalledTimes(2);
      expect(api.readLocalDeliveryFile).toHaveBeenLastCalledWith({ locator: delivery.locator, revision: 5, field: 'report' });
      expect(container.querySelector('[role="alert"]')).toBeNull();
      expect(container.querySelector('[data-testid="readonly-text-workspace"]')?.textContent).toBe('# Delivery report');
    } finally { await unmount(); }
  });

  it('keeps the attempt directory assets on their show commands without a delivery retry', async () => {
    api.showConversationMessageAttachment.mockRejectedValueOnce({ code: 'attachment.not-found', params: {} });
    const { container, unmount } = await mount(<ConversationAssetWorkspacePanel resource={resource} />);
    try {
      expect(container.querySelector('[role="alert"]')?.textContent).toContain(i18n.t('turnFiles.assetLoadFailed'));
      expect(container.querySelector('[data-testid="conversation-asset-retry"]')).toBeNull();
      expect(api.readLocalDeliveryFile).not.toHaveBeenCalled();
    } finally { await unmount(); }
  });
});
