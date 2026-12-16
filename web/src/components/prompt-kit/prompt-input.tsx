"use client"

import { Textarea } from "@/components/ui/textarea"
import {
  Tooltip,
  TooltipContent,
  TooltipProvider,
  TooltipTrigger,
} from "@/components/ui/tooltip"
import { cn } from "@/lib/utils"
import { COMPOSER_LEADING_ADORNMENT_SLOT_CLASS_NAME } from "@/lib/conversation-composer-layout"
import { useLeadingAdornmentTextIndent } from "@/hooks/useLeadingAdornmentTextIndent"
import { InlineSkillText } from "@/components/conversation/InlineSkillText"
import { skillRanges } from "@/lib/inline-skill"
import React, {
  useCallback,
  createContext,
  useContext,
  useLayoutEffect,
  useRef,
  useState,
} from "react"

type PromptInputContextType = {
  isLoading: boolean
  value: string
  setValue: (value: string) => void
  maxHeight: number | string | null
  onSubmit?: () => void
  disabled?: boolean
  textareaRef: React.RefObject<HTMLTextAreaElement | null>
}

const PromptInputContext = createContext<PromptInputContextType>({
  isLoading: false,
  value: "",
  setValue: () => {},
  maxHeight: 240,
  onSubmit: undefined,
  disabled: false,
  textareaRef: React.createRef<HTMLTextAreaElement>(),
})

function usePromptInput() {
  return useContext(PromptInputContext)
}

export function promptInputTextareaSize(
  scrollHeight: number,
  maxHeight: number | string | null,
): { height: string; overflowY: "auto" | "hidden" } {
  if (maxHeight === null) {
    // maxHeight=null：自适应不设上限。textarea 始终撑到内容高度且自身不滚动，
    // 滚动收口由外层容器（如 leading adornment 所在的包装 div）统一接管，
    // 让绝对定位的 adornment 随内容首行一起滚动而不是悬浮遮挡。
    return {
      height: `${scrollHeight}px`,
      overflowY: "hidden",
    }
  }

  if (typeof maxHeight === "number") {
    return {
      height: `${Math.min(scrollHeight, maxHeight)}px`,
      overflowY: scrollHeight > maxHeight ? "auto" : "hidden",
    }
  }

  return {
    height: `min(${scrollHeight}px, ${maxHeight})`,
    overflowY: "auto",
  }
}

const PROMPT_INPUT_INTERACTIVE_SELECTOR = [
  "button",
  "a[href]",
  "input",
  "textarea",
  "select",
  '[role="button"]',
  '[role="combobox"]',
  '[role="menuitem"]',
  '[role="menuitemcheckbox"]',
  '[role="menuitemradio"]',
  '[contenteditable="true"]',
  "[data-prompt-input-interactive]",
].join(",")

export function shouldFocusPromptInputTextarea(target: unknown) {
  if (!target || typeof target !== "object") return true

  const closest = (target as { closest?: (selector: string) => unknown }).closest
  if (typeof closest !== "function") return true

  return !closest.call(target, PROMPT_INPUT_INTERACTIVE_SELECTOR)
}

export type PromptInputProps = {
  isLoading?: boolean
  value?: string
  onValueChange?: (value: string) => void
  /** null = autosize without a cap; the textarea never scrolls itself — an ancestor scroll container owns scrolling. */
  maxHeight?: number | string | null
  onSubmit?: () => void
  children: React.ReactNode
  className?: string
  disabled?: boolean
} & React.ComponentProps<"div">

function PromptInput({
  className,
  isLoading = false,
  maxHeight = 240,
  value,
  onValueChange,
  onSubmit,
  children,
  disabled = false,
  onClick,
  ...props
}: PromptInputProps) {
  const [internalValue, setInternalValue] = useState(value || "")
  const textareaRef = useRef<HTMLTextAreaElement>(null)

  const handleChange = (newValue: string) => {
    setInternalValue(newValue)
    onValueChange?.(newValue)
  }

  const handleClick: React.MouseEventHandler<HTMLDivElement> = (e) => {
    if (!disabled && shouldFocusPromptInputTextarea(e.target)) {
      textareaRef.current?.focus()
    }
    onClick?.(e)
  }

  return (
    <TooltipProvider>
      <PromptInputContext.Provider
        value={{
          isLoading,
          value: value ?? internalValue,
          setValue: onValueChange ?? handleChange,
          maxHeight,
          onSubmit,
          disabled,
          textareaRef,
        }}
      >
        <div
          onClick={handleClick}
          className={cn(
            "border-input bg-background cursor-text rounded-3xl border p-2 shadow-xs",
            disabled && "cursor-not-allowed opacity-60",
            className
          )}
          {...props}
          data-slot="prompt-input"
          data-theme-role="composer"
        >
          {children}
        </div>
      </PromptInputContext.Provider>
    </TooltipProvider>
  )
}

export type PromptInputTextareaProps = {
  disableAutosize?: boolean
  textareaDisabled?: boolean
  valuePrefix?: string
  leadingAdornment?: React.ReactNode
  containerClassName?: string
} & React.ComponentProps<typeof Textarea>

const PROMPT_INPUT_SCROLL_BOTTOM_TOLERANCE_PX = 2

const PROMPT_INPUT_MEASUREMENT_STYLE: React.CSSProperties = {
  position: "absolute",
  top: 0,
  left: 0,
  height: 0,
  minHeight: 0,
  maxHeight: "none",
  overflow: "hidden",
  visibility: "hidden",
  pointerEvents: "none",
}

function PromptInputTextarea({
  className,
  ref: externalRef,
  onKeyDown,
  onScroll,
  onSelect,
  disableAutosize = false,
  textareaDisabled,
  valuePrefix = "",
  leadingAdornment,
  containerClassName,
  style,
  ...props
}: PromptInputTextareaProps) {
  const { value, setValue, maxHeight, onSubmit, disabled, textareaRef } =
    usePromptInput()
  const effectiveDisabled = textareaDisabled ?? disabled
  const effectiveValuePrefix = valuePrefix && value.startsWith(valuePrefix) ? valuePrefix : ""
  const textareaValue = effectiveValuePrefix ? value.slice(effectiveValuePrefix.length) : value
  const skills = React.useMemo(() => skillRanges(textareaValue), [textareaValue])
  const mirrorRef = useRef<HTMLDivElement>(null)
  const hasLeadingAdornment = Boolean(leadingAdornment && effectiveValuePrefix)
  const leadingAdornmentLayout = useLeadingAdornmentTextIndent(hasLeadingAdornment)
  const measurementRef = useRef<HTMLTextAreaElement>(null)
  const scrollStateRef = useRef({ scrollTop: 0, atBottom: true })

  const rememberScrollState = useCallback((el: HTMLTextAreaElement) => {
    scrollStateRef.current = {
      scrollTop: el.scrollTop,
      atBottom: el.scrollHeight - el.scrollTop - el.clientHeight
        <= PROMPT_INPUT_SCROLL_BOTTOM_TOLERANCE_PX,
    }
  }, [])

  const adjustHeight = useCallback((el: HTMLTextAreaElement | null) => {
    const measurement = measurementRef.current
    if (!el || !measurement || disableAutosize) return

    const previousScroll = scrollStateRef.current
    // Never shrink the live textarea for measurement: in uncapped mode that also
    // collapses the ancestor scroll range and clamps its scrollTop to zero.
    measurement.style.width = `${el.getBoundingClientRect().width}px`
    const contentHeight = measurement.scrollHeight
    const size = promptInputTextareaSize(contentHeight, maxHeight)
    el.style.height = size.height
    el.style.overflowY = size.overflowY
    const maxScrollTop = Math.max(0, contentHeight - el.clientHeight)
    if (size.overflowY === "auto") {
      el.scrollTop = previousScroll.atBottom
        ? maxScrollTop
        : Math.min(previousScroll.scrollTop, maxScrollTop)
    }
    scrollStateRef.current = {
      scrollTop: el.scrollTop,
      atBottom: maxScrollTop - el.scrollTop <= PROMPT_INPUT_SCROLL_BOTTOM_TOLERANCE_PX,
    }
  }, [disableAutosize, maxHeight])

  const handleRef = useCallback((el: HTMLTextAreaElement | null) => {
    textareaRef.current = el
    if (typeof externalRef === "function") {
      externalRef(el)
    } else if (externalRef) {
      externalRef.current = el
    }
    if (el) rememberScrollState(el)
  }, [externalRef, rememberScrollState, textareaRef])

  const handleScroll = useCallback((event: React.UIEvent<HTMLTextAreaElement>) => {
    rememberScrollState(event.currentTarget)
    if (mirrorRef.current) mirrorRef.current.scrollTop = event.currentTarget.scrollTop
    onScroll?.(event)
  }, [onScroll, rememberScrollState])

  useLayoutEffect(() => {
    adjustHeight(textareaRef.current)
  }, [adjustHeight, textareaRef, textareaValue])

  useLayoutEffect(() => {
    const el = textareaRef.current
    if (!el || disableAutosize || typeof ResizeObserver === "undefined") return

    const observer = new ResizeObserver(() => {
      // Height changes also trigger this observer; only a new width needs remeasurement.
      if (measurementRef.current?.style.width !== `${el.getBoundingClientRect().width}px`) {
        adjustHeight(el)
      }
    })
    observer.observe(el)
    return () => observer.disconnect()
  }, [adjustHeight, disableAutosize, textareaRef])

  const handleChange = (e: React.ChangeEvent<HTMLTextAreaElement>) => {
    setValue(`${effectiveValuePrefix}${e.target.value}`)
  }

  const handleKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    onKeyDown?.(e)
    if (e.defaultPrevented) return
    if (e.nativeEvent.isComposing || e.keyCode === 229) return
    if (!e.shiftKey && !e.ctrlKey && !e.metaKey && (e.key === "ArrowLeft" || e.key === "ArrowRight")) {
      const el = e.currentTarget, left = e.key === "ArrowLeft"
      const at = el.selectionStart
      const token = el.selectionEnd === at && skills.find(r => left ? at > r.from && at <= r.to : at >= r.from && at < r.to)
      if (token) {
        e.preventDefault()
        const edge = left ? token.from : token.to
        el.setSelectionRange(edge, edge)
        return
      }
    }
    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault()
      onSubmit?.()
    }
  }

  const textareaClassName = cn(
    "text-primary min-h-[44px] min-w-0 flex-1 resize-none border-none bg-transparent shadow-none outline-none focus-visible:ring-0 focus-visible:ring-offset-0 dark:bg-transparent",
    className,
    hasLeadingAdornment && "px-0"
  )

  // The wrapper is always rendered so the textarea keeps its DOM identity (focus and caret) when a
  // leading adornment appears or disappears; only the adornment slot and horizontal inset change.
  return (
    <div
      data-slot="prompt-input-textarea-field"
      data-leading-adornment={hasLeadingAdornment ? "true" : undefined}
      className={cn("relative min-w-0", skills.length && "isolate", hasLeadingAdornment && "px-2.5", containerClassName)}
    >
      {hasLeadingAdornment ? (
        <span
          ref={leadingAdornmentLayout.adornmentRef}
          className={cn(COMPOSER_LEADING_ADORNMENT_SLOT_CLASS_NAME, "left-2.5 top-2")}
        >
          {leadingAdornment}
        </span>
      ) : null}
      <Textarea
        ref={handleRef}
        value={textareaValue}
        style={{
          ...style,
          ...leadingAdornmentLayout.textareaStyle,
          ...(skills.length ? { color: "transparent", caretColor: "var(--foreground)" } : {}),
        }}
        onChange={handleChange}
        onKeyDown={handleKeyDown}
        onScroll={handleScroll}
        onSelect={(event) => {
          const el = event.currentTarget
          let from = el.selectionStart, to = el.selectionEnd
          for (const r of skills) {
            if (from === to && r.from < from && from < r.to) {
              from = to = from - r.from < r.to - from ? r.from : r.to
              break
            }
            if (r.from < from && from < r.to) from = r.from
            if (r.from < to && to < r.to) to = r.to
          }
          if (from !== el.selectionStart || to !== el.selectionEnd) el.setSelectionRange(from, to, el.selectionDirection)
          onSelect?.(event)
        }}
        className={cn(
          textareaClassName,
          // Keep raw skill delimiters hidden even when the theme colors selected text.
          skills.length && "relative z-[1] bg-transparent dark:bg-transparent selection:text-transparent selection:bg-primary/20"
        )}
        rows={1}
        disabled={effectiveDisabled}
        {...props}
      />
      {/* The native selection and caret must paint above the skill backgrounds. */}
      {skills.length > 0 && <div ref={mirrorRef} aria-hidden="true"
        className={cn("pointer-events-none absolute inset-0 z-0 overflow-hidden whitespace-pre-wrap break-words px-3 py-2 text-base md:text-sm", textareaClassName, "block overflow-hidden text-foreground", hasLeadingAdornment && "inset-x-2.5 w-auto")}
        style={{ ...style, ...leadingAdornmentLayout.textareaStyle }}>
        <InlineSkillText text={textareaValue} />
      </div>}
      {!disableAutosize ? (
        <Textarea
          ref={measurementRef}
          data-slot="prompt-input-measurement"
          aria-hidden="true"
          tabIndex={-1}
          readOnly
          rows={1}
          value={textareaValue || props.placeholder || " "}
          wrap={props.wrap}
          dir={props.dir}
          className={textareaClassName}
          style={{
            ...style,
            ...leadingAdornmentLayout.textareaStyle,
            ...PROMPT_INPUT_MEASUREMENT_STYLE,
          }}
        />
      ) : null}
    </div>
  )
}

export type PromptInputActionsProps = React.HTMLAttributes<HTMLDivElement>

function PromptInputActions({
  children,
  className,
  ...props
}: PromptInputActionsProps) {
  return (
    <div className={cn("flex items-center gap-2", className)} {...props}>
      {children}
    </div>
  )
}

export type PromptInputActionProps = {
  className?: string
  tooltip: React.ReactNode
  children: React.ReactNode
  side?: "top" | "bottom" | "left" | "right"
} & React.HTMLAttributes<HTMLSpanElement>

function PromptInputAction({
  tooltip,
  children,
  className,
  side = "top",
  ...props
}: PromptInputActionProps) {
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <span
          data-slot="prompt-input-action"
          className={cn("inline-flex", className)}
          onClick={(event) => event.stopPropagation()}
          {...props}
        >
          {children}
        </span>
      </TooltipTrigger>
      <TooltipContent side={side}>{tooltip}</TooltipContent>
    </Tooltip>
  )
}

export {
  PromptInput,
  PromptInputTextarea,
  PromptInputActions,
  PromptInputAction,
}
