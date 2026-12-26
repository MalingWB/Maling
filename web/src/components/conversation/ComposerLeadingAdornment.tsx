import type { Ref } from 'react';
import { useTranslation } from 'react-i18next';
import { ClipboardList, Hammer, X } from 'lucide-react';
import { Badge } from '@/components/ui/badge';
import { SlashCommandInputTag } from '@/components/conversation/SlashCommandInputTag';
import { COMPOSER_LEADING_ADORNMENT_SLOT_CLASS_NAME } from '@/lib/conversation-composer-layout';
import { LEADING_ADORNMENT_GAP } from '@/hooks/useLeadingAdornmentTextIndent';
import type {
  ConversationComposerForgeBinding, ConversationComposerRemoteTaskBinding,
} from '@/lib/conversation-composer-draft';
import { agentIconClass, agentIconSrc } from '@/lib/agent-icons';
import type { CommittedSlashItem } from '@/lib/slash-command';

/**
 * composer 正文首行的 leading adornment 槽：已提交 slash/role 标签、铸造绑定 chip 与远程任务标记并排呈现。
 * 槽容器挂 useLeadingAdornmentTextIndent 的 adornmentRef：首行按槽总宽缩进让位，换行回到
 * 左缘（标准 CSS text-indent 只作用于首行）。slash 标签锚定正文第一个 token，排在最前。
 */
interface ComposerLeadingAdornmentProps {
  /// 已提交的 slash/role 项（正文开头的 `@role `/`/cmd ` token），null = 未提交。
  committedSlashCommand: CommittedSlashItem | null;
  /// 工作流铸造绑定（会话「铸造为工作流」prefill 的 draft.forge），null = 未绑定。
  forgeBinding: ConversationComposerForgeBinding | null;
  /// 需求管理「执行」绑定的远程任务，null = 未绑定。
  remoteTaskBinding: ConversationComposerRemoteTaskBinding | null;
  /// slash 标签的 agent 图标 key（kind=command 时按 agent 取图标）。
  slashAgentIconKey?: string;
  /// 槽容器 ref：由 useLeadingAdornmentTextIndent 提供，用于测量总宽做首行缩进。
  adornmentRef: Ref<HTMLSpanElement>;
  /// 解除铸造绑定（点 chip ×）。
  onUnbindForge: () => void;
  /// 解除远程任务绑定（点标记 ×）；正文保留，草稿降级为普通会话。
  onUnbindRemoteTask: () => void;
  remoteTaskLocked?: boolean;
}

export function ComposerLeadingAdornment({
  committedSlashCommand,
  forgeBinding,
  remoteTaskBinding,
  slashAgentIconKey,
  adornmentRef,
  onUnbindForge,
  onUnbindRemoteTask,
  remoteTaskLocked,
}: ComposerLeadingAdornmentProps) {
  const { t } = useTranslation();
  if (!committedSlashCommand && !forgeBinding && !remoteTaskBinding) return null;
  return (
    // max-w-full：窄窗口下槽宽受滚动容器约束（首行 text-indent = 槽总宽 + gap 不超出行宽），
    // 溢出压力由 chip 内 truncate 消化（min-w-0 允许 Badge 随槽收缩）。
    <span
      ref={adornmentRef}
      className={`${COMPOSER_LEADING_ADORNMENT_SLOT_CLASS_NAME} left-0 top-2 max-w-full`}
      style={{ gap: LEADING_ADORNMENT_GAP }}
    >
      {committedSlashCommand ? (
        <SlashCommandInputTag
          prefix={committedSlashCommand.prefix}
          description={committedSlashCommand.item.description}
          content={committedSlashCommand.item.content}
          kind={committedSlashCommand.item.kind}
          iconSrc={committedSlashCommand.item.kind === 'role'
            ? '/logo.svg'
            : slashAgentIconKey
              ? agentIconSrc(slashAgentIconKey)
              : '/logo.svg'}
          iconClassName={committedSlashCommand.item.kind === 'command' && slashAgentIconKey
            ? agentIconClass(slashAgentIconKey)
            : undefined}
        />
      ) : null}
      {forgeBinding ? (
        <Badge
          variant="secondary"
          className="min-w-0 gap-1 h-6 rounded-md border-accent-foreground/15 bg-accent px-2 text-[0.75rem] font-medium text-accent-foreground"
        >
          <Hammer className="size-3 shrink-0" />
          <span className="max-w-[260px] truncate">
            {t('conversation.composer.forgeBindingTag', { title: forgeBinding.title })}
          </span>
          <button
            type="button"
            aria-label={t('conversation.composer.removeForgeBinding')}
            onClick={onUnbindForge}
            className="ml-0.5 inline-flex size-3.5 shrink-0 items-center justify-center rounded-sm hover:bg-accent-foreground/15"
          >
            <X className="size-3" />
          </button>
        </Badge>
      ) : null}
      {remoteTaskBinding ? (
        <Badge
          variant="secondary"
          className="min-w-0 gap-1 h-6 rounded-md border-accent-foreground/15 bg-accent px-2 text-[0.75rem] font-medium text-accent-foreground"
        >
          <ClipboardList className="size-3 shrink-0" />
          <span className="max-w-[260px] truncate">{remoteTaskBinding.title}</span>
          <button
            type="button"
            aria-label={t('conversation.composer.removeRemoteTask')}
            disabled={remoteTaskLocked}
            onClick={onUnbindRemoteTask}
            className="ml-0.5 inline-flex size-3.5 shrink-0 items-center justify-center rounded-sm hover:bg-accent-foreground/15"
          >
            <X className="size-3" />
          </button>
        </Badge>
      ) : null}
    </span>
  );
}
