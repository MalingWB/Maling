import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { KeyRound } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import type { TerminalOtpRequest } from '@/lib/terminal-otp-bus';

/** 多提示归一：`undefined`（reconcile 兜底，提示不可知）按单条通用提示渲染；
 *  `[]` 是合法的 0 提示轮（RFC 4256 InfoRequest），保持为空——伪造输入框会让
 *  answers 数量与后端 prompt_count 不符（F4-1，评审 round 4）。 */
function normalizePrompts(request: TerminalOtpRequest) {
  return request.prompts === undefined ? [{ text: '', echo: false }] : request.prompts;
}

/**
 * 会话内口令输入卡片（连接→对话）：agent 通过连接 MCP 工具打开的远程会话进入
 * 口令等待时，输入框直接出现在发起它的对话里（AskUserQuestion 式，非阻塞），
 * 与终端面板解耦。提交走 provide_terminal_auth（修复11前端：answers 数组与
 * prompts 按序一一对应），口令不经过模型。
 */
export function ConversationOtpCard({
  request,
  onSubmit,
  onDismiss,
}: {
  request: TerminalOtpRequest;
  onSubmit: (sessionId: string, answers: string[]) => Promise<void>;
  onDismiss: (sessionId: string) => void;
}) {
  const { t } = useTranslation();
  const prompts = normalizePrompts(request);
  const [answers, setAnswers] = useState<string[]>(() => prompts.map(() => ''));
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // C-10（评审 round 1）：answers 必须随提示数量/内容变化重置，与
  // TerminalOtpDialog 保持一致。此前没有任何同步——同一张卡片被 reconcile
  // 更新成新一轮（提示数量变化）时，answers 仍是上一轮的长度，提交时后端
  // 数量校验失败，且多出的输入框为空、少掉的答案无法表达。
  // 用内容指纹而非引用：reconcile 重建相同内容的数组不应清空用户输入。
  // F4-4（评审 round 4）：用 JSON 编码而非分隔符拼接——`join('\u0001')`
  // 不是单射（text 含分隔符/形如 `0|` 的片段时，一个提示与两个提示可产生
  // 相同指纹，新一轮就不会复位 answers，提交数量与后端不符）。JSON 的转义
  // 保证任意文本都可区分。
  const promptSignature = JSON.stringify(prompts.map((prompt) => [prompt.echo ? 1 : 0, prompt.text]));

  useEffect(() => {
    setAnswers(prompts.map(() => ''));
    setError(null);
    // prompts 由 promptSignature 完整表达。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [request.sessionId, promptSignature]);

  const setAnswer = (index: number, value: string) => {
    setAnswers((current) => {
      const next = current.slice();
      next[index] = value;
      return next;
    });
  };

  const allFilled = answers.every((answer) => answer.trim().length > 0);

  const submit = async () => {
    if (!allFilled || submitting) return;
    setSubmitting(true);
    setError(null);
    try {
      await onSubmit(request.sessionId, answers);
    } catch {
      // 提交被拒绝（认证失败 / 会话已结束）：保留输入让用户重试或放弃。
      setSubmitting(false);
      setError(t('terminal.otpSubmitFailed'));
    }
  };

  return (
    <div
      data-conversation-otp-card="true"
      className="mx-2 mb-2 flex items-center gap-2 rounded-lg border border-border/60 bg-transparent px-3 py-2"
    >
      <KeyRound aria-hidden className="size-4 shrink-0 text-foreground" />
      <div className="flex min-w-0 flex-1 flex-col gap-1">
        <div className="truncate text-xs font-medium text-foreground">
          {request.label
            ? t('terminal.otpDialogTitleNamed', { name: request.label })
            : t('terminal.otpDialogTitle')}
        </div>
        {request.message ? (
          <p className="truncate text-xs text-muted-foreground">{request.message}</p>
        ) : null}
        {error ? (
          <p className="text-xs text-destructive" role="alert">{error}</p>
        ) : null}
      </div>
      {prompts.map((prompt, index) => (
        <Input
          key={index}
          type={prompt.echo ? 'text' : 'password'}
          value={answers[index] ?? ''}
          onChange={(event) => setAnswer(index, event.target.value)}
          placeholder={prompt.text || t('terminal.authPromptPlaceholder')}
          aria-label={prompt.text || t('terminal.authPromptPlaceholder')}
          autoFocus={index === 0}
          disabled={submitting}
          className="h-8 w-44 shrink-0"
          onKeyDown={(event) => { if (event.key === 'Enter' && index === prompts.length - 1) void submit(); }}
        />
      ))}
      <Button size="sm" className="h-8 shrink-0" disabled={!allFilled || submitting} onClick={() => void submit()}>
        {t('terminal.authPromptSubmit')}
      </Button>
      <Button
        size="sm"
        variant="ghost"
        className="h-8 shrink-0"
        disabled={submitting}
        onClick={() => onDismiss(request.sessionId)}
      >
        {t('common.cancel')}
      </Button>
    </div>
  );
}
