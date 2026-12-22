import { describe, expect, it } from 'vitest';

import { deriveConnectionToolsRecovery } from '@/components/acp/ACPChatDialog';
import { CONNECTION_TOOLS_MISSING_MARKER } from '@/lib/slash-command';

type Item = { kind: string; content?: string | null };

function user(text: string): Item {
  return { kind: 'userTextDelta', content: text };
}
function agent(text: string): Item {
  return { kind: 'textDelta', content: text };
}
function toolCall(): Item {
  return { kind: 'toolCall', content: null };
}

describe('deriveConnectionToolsRecovery', () => {
  const userAsk = user('连接webank通过wessh aidx-core来查看日志');

  it('only inspects the latest message, even when history omits a whole-file diff body', () => {
    const original = { ...userAsk, raw: { quotes: [{ text: '', source: { kind: 'diff', scope: 'file' } }] } };
    expect(deriveConnectionToolsRecovery([original, agent(CONNECTION_TOOLS_MISSING_MARKER)])).toBe(true);
    expect(deriveConnectionToolsRecovery([agent(CONNECTION_TOOLS_MISSING_MARKER)])).toBe(true);
  });

  it('ignores non-message items after the marker message', () => {
    const recovery = deriveConnectionToolsRecovery([
      userAsk,
      agent(`中断说明 ${CONNECTION_TOOLS_MISSING_MARKER}`),
      toolCall(),
      { kind: 'usageUpdate', content: null },
    ]);
    expect(recovery).toBe(true);
  });

  it('clears once the user sends a new message after the marker', () => {
    const recovery = deriveConnectionToolsRecovery([
      userAsk,
      agent(`失败 ${CONNECTION_TOOLS_MISSING_MARKER}`),
      user('重发：继续看日志'),
    ]);
    expect(recovery).toBe(false);
  });

  it('does not trigger for ordinary agent replies or a stale marker deep in history', () => {
    expect(deriveConnectionToolsRecovery([userAsk, agent('已连接，开始查看日志')])).toBe(false);
    // 历史轮次里出现过标记，但之后有新一轮正常对话 → 不触发。
    const recovery = deriveConnectionToolsRecovery([
      user('第一轮'),
      agent(`早前的失联 ${CONNECTION_TOOLS_MISSING_MARKER}`),
      user('第二轮'),
      agent('本轮一切正常'),
    ]);
    expect(recovery).toBe(false);
  });
});
