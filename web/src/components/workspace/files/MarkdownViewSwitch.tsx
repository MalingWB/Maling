import { ChevronDown, Code2, Eye, PenLine } from 'lucide-react';
import type { ReactNode } from 'react';
import { Button } from '@/components/ui/button';
import { DropdownMenu, DropdownMenuContent, DropdownMenuRadioGroup, DropdownMenuRadioItem, DropdownMenuTrigger } from '@/components/ui/dropdown-menu';
import { useTranslation } from 'react-i18next';
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import type { MarkdownViewMode } from '@/lib/markdown-view-preference';

/**
 * Whether the「编辑」(rich) option is offered, and why not when it is not. `pending-check` means
 * admission is still being decided (the lossless check runs off the critical path): the option
 * renders disabled without a refusal reason, and a remembered rich preference waits for it.
 */
export type RichViewOption = 'hidden' | 'pending-check' | 'available' | 'unavailable-size' | 'unavailable-lossless';

interface MarkdownViewSwitchProps {
  value: MarkdownViewMode;
  onChange: (mode: MarkdownViewMode) => void;
  /** The preview side is unavailable (for example above the live-preview size limit). */
  previewUnavailable?: boolean;
  /** An offered but unavailable rich option stays visible with the reason, so the user knows it exists. */
  rich?: RichViewOption;
  pending?: boolean;
}

/**
 * Segmented view switch shared by every Markdown and HTML surface: "编辑 | 预览 | 源码" where the
 * rich editor is available, otherwise "预览 | 源码". It is a standard Tabs group: keyboard users
 * move between the triggers with arrow keys and activate with Enter/Space.
 */
export function MarkdownViewSwitch({ value, onChange, previewUnavailable = false, rich = 'hidden', pending = false }: MarkdownViewSwitchProps) {
  const { t } = useTranslation();
  const richUnavailable = rich === 'unavailable-size' || rich === 'unavailable-lossless';
  const richDisabled = pending || richUnavailable || rich === 'pending-check';
  const richTrigger = (
    <TabsTrigger
      value="rich"
      disabled={richDisabled}
      className="h-6 gap-1 px-2 text-xs"
      data-markdown-view-option="rich"
      data-markdown-view-option-unavailable={richUnavailable ? rich : undefined}
    >
      <PenLine className="size-3" aria-hidden="true" />
      {t('workspace.filesPanel.markdownView.rich')}
    </TabsTrigger>
  );
  // Only an unavailable option carries a tooltip (the reason); a tooltip trigger would merge its
  // own `data-state` onto the tab and hide the active state from assistive technology.
  const richOption = rich === 'hidden' ? null : richUnavailable ? (
    <Tooltip>
      <TooltipTrigger asChild>{richTrigger}</TooltipTrigger>
      <TooltipContent side="bottom">
        {t(rich === 'unavailable-size' ? 'workspace.filesPanel.markdownView.richUnavailableSize' : 'workspace.filesPanel.markdownView.richUnavailableLossless')}
      </TooltipContent>
    </Tooltip>
  ) : richTrigger;
  return (
    <Tabs
      value={value}
      onValueChange={(next) => {
        if ((next === 'rich' || next === 'preview' || next === 'source') && next !== value) onChange(next);
      }}
      data-markdown-view-switch="true"
    >
      <TabsList variant="default" className="group-data-[orientation=horizontal]/tabs:h-7 rounded-md">
        {richOption}
        <TabsTrigger
          value="preview"
          disabled={pending || previewUnavailable}
          className="h-6 gap-1 px-2 text-xs"
          data-markdown-view-option="preview"
        >
          <Eye className="size-3" aria-hidden="true" />
          {t('workspace.filesPanel.markdownView.preview')}
        </TabsTrigger>
        <TabsTrigger
          value="source"
          disabled={pending}
          className="h-6 gap-1 px-2 text-xs"
          data-markdown-view-option="source"
        >
          <Code2 className="size-3" aria-hidden="true" />
          {t('workspace.filesPanel.markdownView.source')}
        </TabsTrigger>
      </TabsList>
    </Tabs>
  );
}

/**
 * Compact mode picker for the rich editor's toolbar row, where the full segmented control would
 * leave no room for tools on a narrow panel: the trigger names the current mode and the menu
 * offers 编辑 / 预览 / 源码 as radio items carrying the same `data-markdown-view-option` hooks.
 */
export function MarkdownViewMenu({ value, onChange, pending = false, richUnavailable }: {
  value: MarkdownViewMode;
  onChange: (mode: MarkdownViewMode) => void;
  pending?: boolean;
  richUnavailable?: boolean;
}) {
  const { t } = useTranslation();
  const items: Array<{ mode: MarkdownViewMode; label: string; icon: ReactNode; unavailable?: boolean }> = [
    { mode: 'rich', label: t('workspace.filesPanel.markdownView.rich'), icon: <PenLine className="size-3.5" />, unavailable: Boolean(richUnavailable) },
    { mode: 'preview', label: t('workspace.filesPanel.markdownView.preview'), icon: <Eye className="size-3.5" /> },
    { mode: 'source', label: t('workspace.filesPanel.markdownView.source'), icon: <Code2 className="size-3.5" /> },
  ];
  const current = items.find((item) => item.mode === value) ?? items[1]!;
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button type="button" variant="ghost" className="h-6 gap-1 px-2 text-xs" aria-label={`${t('workspace.filesPanel.markdownView.label')}: ${current.label}`}
          data-markdown-view-menu="true" disabled={pending} onMouseDown={(event) => event.preventDefault()}>
          {current.icon}
          {current.label}
          <ChevronDown className="size-3" />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" aria-label={t('workspace.filesPanel.markdownView.label')}>
        <DropdownMenuRadioGroup value={value} onValueChange={(next) => {
          if ((next === 'rich' || next === 'preview' || next === 'source') && next !== value) onChange(next);
        }}>
          {items.map((item) => (
            <DropdownMenuRadioItem key={item.mode} value={item.mode} disabled={pending || item.unavailable} data-markdown-view-option={item.mode}
              data-markdown-view-option-unavailable={item.unavailable ? 'unavailable-lossless' : undefined} className="gap-2 text-xs [&_svg]:size-3.5">
              {item.icon}
              {item.label}
            </DropdownMenuRadioItem>
          ))}
        </DropdownMenuRadioGroup>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
