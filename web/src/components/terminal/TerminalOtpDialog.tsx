import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Dialog, DialogContent } from '@/components/ui/dialog';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import type { TerminalAuthPromptVm } from '@/types';

export interface TerminalOtpDialogState {
  sessionId: string;
  /** 旧负载单条消息 / 新负载 instructions 的简化展示。 */
  message: string;
  /** 修复11前端：多提示（RFC 4256）。缺省回退为单条通用密码提示。 */
  prompts?: TerminalAuthPromptVm[];
  /** 连接名（用于标题展示），缺失时回退到通用标题。 */
  label?: string | null;
}

/** 多提示归一：`undefined`（reconcile 兜底，提示不可知）按单条通用提示渲染；
 *  `[]` 是合法的 0 提示轮（RFC 4256 InfoRequest），必须保持为空——伪造一个
 *  输入框会让 answers 数量与后端 prompt_count 不符（F4-1，评审 round 4）。 */
function normalizePrompts(prompts: TerminalAuthPromptVm[] | undefined): TerminalAuthPromptVm[] {
  return prompts === undefined ? [{ text: '', echo: false }] : prompts;
}

/**
 * OTP 代输弹窗（连接→对话）：agent 驱动的远程会话需要动态口令时的**权威输入口**。
 * 与终端面板挂载状态完全解耦——authPrompt 事件在 App 壳层触发，无论终端面板是否
 * 打开、是否错过事件，弹窗都会出现。提交走既有 provide_terminal_auth 通道
 * （修复11前端：answers 数组与 prompts 按序一一对应）；关闭（取消）表示放弃本次
 * 输入，会话将在 120s 后以 auth-required 失败，agent 可自动重试 open_connection
 * 触发新弹窗。
 */
export function TerminalOtpDialog({
  otp,
  onSubmit,
  onClose,
}: {
  otp: TerminalOtpDialogState;
  onSubmit: (sessionId: string, answers: string[]) => Promise<void>;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const prompts = normalizePrompts(otp.prompts);
  const [answers, setAnswers] = useState<string[]>(() => prompts.map(() => ''));
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // C-9（评审 round 1）：重置条件必须是提示的**内容指纹**，不是 `otp.prompts`
  // 引用。reconcile / 事件重放会用内容相同的重建数组驱动重渲染，引用一变
  // 旧实现就清空用户已输入的答案——用户在输入过程中被打断。
  // F4-4（评审 round 4）：用 JSON 编码而非分隔符拼接——`join('\u0001')`
  // 不是单射（text 含分隔符/形如 `0|` 的片段时，一个提示与两个提示可产生
  // 相同指纹，新一轮就不会复位 answers，提交数量与后端不符）。JSON 的转义
  // 保证任意文本都可区分。
  const promptSignature = JSON.stringify(prompts.map((prompt) => [prompt.echo ? 1 : 0, prompt.text]));

  // sessionId 变化（新弹窗）或提示内容真正变化（新一轮）时重置输入。
  useEffect(() => {
    setAnswers(prompts.map(() => ''));
    setError(null);
    // prompts 由 promptSignature 完整表达（数量/文本/echo），引用变化不算新轮次。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [otp.sessionId, promptSignature]);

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
      await onSubmit(otp.sessionId, answers);
      onClose();
    } catch {
      setError(t('terminal.otpSubmitFailed'));
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <Dialog open onOpenChange={(open) => { if (!open) onClose(); }}>
      <DialogContent className="max-w-md" data-terminal-otp-dialog="true">
        <div className="flex flex-col gap-3">
          <div className="text-sm font-medium text-foreground">
            {otp.label
              ? t('terminal.otpDialogTitleNamed', { name: otp.label })
              : t('terminal.otpDialogTitle')}
          </div>
          {otp.message ? (
            <p className="text-xs text-muted-foreground">{otp.message}</p>
          ) : null}
          {prompts.map((prompt, index) => (
            <div key={index} className="flex flex-col gap-1">
              {prompt.text ? (
                <span className="text-xs text-muted-foreground">{prompt.text}</span>
              ) : null}
              <Input
                type={prompt.echo ? 'text' : 'password'}
                value={answers[index] ?? ''}
                onChange={(event) => setAnswer(index, event.target.value)}
                placeholder={t('terminal.authPromptPlaceholder')}
                aria-label={prompt.text || t('terminal.authPromptPlaceholder')}
                autoFocus={index === 0}
                disabled={submitting}
                onKeyDown={(event) => { if (event.key === 'Enter' && index === prompts.length - 1) void submit(); }}
              />
            </div>
          ))}
          {error ? (
            <p className="text-xs text-destructive" role="alert">{error}</p>
          ) : null}
          <div className="flex items-center justify-end gap-2">
            <Button size="sm" variant="ghost" onClick={onClose} disabled={submitting}>
              {t('common.cancel')}
            </Button>
            <Button size="sm" onClick={() => void submit()} disabled={!allFilled || submitting}>
              {t('terminal.authPromptSubmit')}
            </Button>
          </div>
        </div>
      </DialogContent>
    </Dialog>
  );
}
