/**
 * authPrompt 事件负载归一化（C-2 / C-7，评审 round 2）。
 *
 * 后端在多提示契约（{name, instructions, prompts: [{text, echo}]}）与更早的
 * 单消息负载（{message}）之间过渡；两个订阅点（TerminalPanel 与 App 壳层）
 * 必须对同一事件做出同一解释。此前 TerminalPanel 有防御而 App 壳层无条件
 * 访问 `event.prompts.map` ——旧负载一旦出现，壳层监听器抛 TypeError，口令
 * 弹窗/卡片不出现。归一规则抽到这里共用：
 * - 旧负载 {message} → 单条掩码通用提示；
 * - 新负载 prompts 缺失/非数组（契约违反，C-7）→ 同样归一为单条通用提示，
 *   而不是在渲染路径抛 TypeError；
 * - message 缺失时 instructions/message 相互兜底，保证桥与面板总有可用文案。
 */

import type { ConnectionRunLocatorVm, TerminalAuthPromptVm } from '@/types';

export interface NormalizedAuthPromptEvent {
  /** 连接名（标题展示），旧负载没有；缺失时调用方回退会话标签。 */
  name: string | null;
  /** 展示文案：instructions 优先，回退旧负载 message，再回退空串。 */
  instructions: string;
  /** 与后端当轮提示一一对应；合法 0 提示（RFC 4256 信息请求）保持为空数组。 */
  prompts: TerminalAuthPromptVm[];
  /** 发起会话的对话 run 定位（R3F-1：此前自引用循环类型导致 tsc TS2502）。 */
  origin: ConnectionRunLocatorVm | null;
}

interface AuthPromptEventShape {
  sessionId: string;
  name?: string | null;
  instructions?: string;
  message?: string;
  prompts?: unknown;
  origin?: unknown;
}

/**
 * 归一 prompts 数组。`legacy=true`（旧 {message} 负载，无 instructions 字段）
 * 恒返回单条通用掩码提示；`legacy=false` 时保留合法的 0 提示数组（RFC 4256
 * 信息请求，前端据此立即发空数组——必须与「契约违反」区分开）。
 * prompts 缺失/非数组，或数组非空但全部元素非法时，归一为单条通用掩码提示。
 */
export function normalizeAuthPromptPrompts(
  prompts: unknown,
  legacy: boolean,
): TerminalAuthPromptVm[] {
  if (legacy) return [{ text: '', echo: false }];
  if (!Array.isArray(prompts)) return [{ text: '', echo: false }];
  const normalized: TerminalAuthPromptVm[] = [];
  for (const prompt of prompts) {
    if (prompt && typeof prompt === 'object' && typeof (prompt as { text?: unknown }).text === 'string') {
      normalized.push({
        text: (prompt as { text: string }).text,
        echo: (prompt as { echo?: unknown }).echo === true,
      });
    }
  }
  // 合法空数组（0 提示信息请求）保持为空；非空但全非法 → 兜底单提示。
  return normalized.length > 0 || prompts.length === 0
    ? normalized
    : [{ text: '', echo: false }];
}

/**
 * 归一 authPrompt 事件负载：旧 {message}、新契约、契约违反（prompts 缺失）
 * 都映射到同一种可用形态。两个订阅点共用，防御不再不对称。
 *
 * 判定规则（与形态矩阵一一对应）：
 * - prompts 是数组 → 清洗后使用；合法空数组（RFC 4256 信息请求）保持为空；
 * - prompts 缺失/非数组 → 单条通用掩码提示兜底（无论新旧负载）；
 * - 文案 instructions 优先，回退旧负载 message，再回退空串。
 */
export function normalizeAuthPromptEvent(event: unknown): NormalizedAuthPromptEvent {
  const shape = (event ?? {}) as AuthPromptEventShape;
  const prompts = normalizeAuthPromptPrompts(
    shape.prompts,
    !Array.isArray(shape.prompts) && typeof shape.instructions !== 'string',
  );
  const instructions = typeof shape.instructions === 'string'
    ? shape.instructions
    : typeof shape.message === 'string'
      ? shape.message
      : '';
  return {
    name: typeof shape.name === 'string' && shape.name.length > 0 ? shape.name : null,
    instructions,
    prompts,
    origin: (shape.origin ?? null) as ConnectionRunLocatorVm | null,
  };
}
