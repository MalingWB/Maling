/** @vitest-environment jsdom */

import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { overlayPortalHostId } from "@/lib/portal-container";

const stableMocks = vi.hoisted(() => ({
  t: (key: string) => key,
}));

vi.mock("react-i18next", () => ({
  useTranslation: () => ({ t: stableMocks.t }),
}));

vi.mock("@/components/shared/AttachmentComponents", () => ({
  AttachmentChipsList: () => null,
  AttachmentPreviewDialogs: () => null,
}));

vi.mock("@/lib/attachment-service", () => {
  const clearAttachments = vi.fn();
  return {
    useAttachmentPicker: () => ({
      attachments: [],
      fileError: null,
      fileInputRef: { current: null },
      addFiles: vi.fn(),
      handleFilesFromInput: vi.fn(),
      removeAttachment: vi.fn(),
      clearAttachments,
      resolveAttachmentInputs: vi.fn().mockResolvedValue([]),
      dropZoneHandlers: {},
      previewImage: null,
      setPreviewImage: vi.fn(),
      textPreview: null,
      setTextPreview: vi.fn(),
      handlePreviewAttachment: vi.fn(),
    }),
    useWindowDragGuard: () => {},
  };
});

const runtimeApiMocks = vi.hoisted(() => ({
  getConversationSidebarBootstrap: vi.fn(),
  getConversationTaskPage: vi.fn(),
  listFeedbackSessionCandidates: vi.fn(),
  previewFeedbackSessionArchive: vi.fn(),
  submitFeedback: vi.fn(),
}));

vi.mock("@/api/client", () => ({
  getRuntimeApi: () => runtimeApiMocks,
}));

import { FeedbackDialog } from "@/components/feedback/FeedbackDialog";

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

const longSessionTitle =
  "A very long feedback-related session title that must stay inside the dialog card even when it contains an unbreakable identifier such as task-123456789012345678901234567890";
const recent = { projectId: "workspace-2", taskId: "task-001", taskUuid: "recent-uuid", workspaceName: "Workspace B", title: longSessionTitle };
const older = { projectId: "workspace-1", taskId: "task-025", taskUuid: "older-uuid", workspaceName: "Workspace A", title: "旧会话 25" };
const archive = { withinLimits: true, uncompressedBytes: 100, fileCount: 4, maxUncompressedBytes: 1000, maxFileCount: 10 };
const workspaces = [{ projectId: "workspace-1", name: "Workspace A" }, { projectId: "workspace-2", name: "Workspace B" }];
const page = (items = [recent], cursor: string | null = null) => ({ items, workspaces, nextCursor: cursor, indexStatus: "ready", errors: [] });
const picker = () => document.querySelector<HTMLButtonElement>('[data-slot="popover-trigger"]')!;
const options = () => [...document.querySelectorAll<HTMLElement>('[data-slot="command-item"]')];
const action = (key: string) => [...document.querySelectorAll<HTMLButtonElement>('button')].find(button => button.textContent === key)!;
const workspaceTrigger = () => document.querySelector<HTMLButtonElement>('[data-slot="select-trigger"]')!;
const workspaceMenu = () => document.querySelector<HTMLElement>('[data-slot="select-content"]')!;

async function pressEnterOn(element: HTMLElement) {
  await act(async () => {
    element.focus();
    element.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
  });
}

function replaceText(input: HTMLInputElement | HTMLTextAreaElement, text: string) {
  const prototype = input instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
  Object.getOwnPropertyDescriptor(prototype, "value")!.set!.call(input, text);
  input.dispatchEvent(new Event("input", { bubbles: true }));
}

async function mount(currentSession?: typeof older) {
  const host = document.body.appendChild(document.createElement("div"));
  const root = createRoot(host);
  await act(async () => root.render(<FeedbackDialog open currentSession={currentSession} onOpenChange={() => {}} />));
  return () => act(async () => { root.unmount(); host.remove(); });
}

describe("FeedbackDialog related session selector layout", () => {
  beforeEach(() => {
    const overlayHost = document.body.appendChild(document.createElement("div"));
    overlayHost.id = overlayPortalHostId;
    Element.prototype.scrollIntoView = () => {};
    vi.stubGlobal("ResizeObserver", class { observe() {} unobserve() {} disconnect() {} });
    runtimeApiMocks.getConversationSidebarBootstrap.mockResolvedValue({
      workspaces: [{ projectId: "workspace-1", name: "Workspace" }],
    });
    runtimeApiMocks.getConversationTaskPage.mockImplementation(async () => {
      const page = {
        projectId: "workspace-1",
        tasks: [{ taskId: "task-1", title: longSessionTitle }],
      };
      return page;
    });
    runtimeApiMocks.listFeedbackSessionCandidates.mockResolvedValue(page());
    runtimeApiMocks.previewFeedbackSessionArchive.mockResolvedValue(archive);
    runtimeApiMocks.submitFeedback.mockRejectedValue({ code: "feedback.server-error" });
  });

  afterEach(() => {
    vi.resetAllMocks();
    vi.unstubAllGlobals();
    document.body.replaceChildren();
  });

  it("only queries recent candidates when the picker opens", async () => {
    const container = document.body.appendChild(document.createElement("div"));
    const root = createRoot(container);
    try {
      await act(async () => root.render(<FeedbackDialog open onOpenChange={() => {}} />));
      expect(runtimeApiMocks.getConversationSidebarBootstrap).not.toHaveBeenCalled();
      expect(runtimeApiMocks.listFeedbackSessionCandidates).not.toHaveBeenCalled();
      const picker = document.querySelector<HTMLButtonElement>('[aria-haspopup="dialog"][aria-expanded]');
      expect(picker).not.toBeNull();
      await act(async () => picker?.click());
      await vi.waitFor(() => expect(runtimeApiMocks.listFeedbackSessionCandidates).toHaveBeenCalledTimes(1));
      expect(runtimeApiMocks.previewFeedbackSessionArchive).not.toHaveBeenCalled();
    } finally {
      await act(async () => root.unmount());
    }
  });

  it("lets the selected session value shrink instead of expanding the dialog card", async () => {
    const dispose = await mount();
    try {
      expect(picker().classList.contains("min-w-0")).toBe(true);
      expect(picker().querySelector(".truncate")?.classList.contains("min-w-0")).toBe(true);
      await act(async () => picker().click());
      await vi.waitFor(() => expect(options()[0]?.textContent).toContain(longSessionTitle));
      expect(options()[0].classList.contains("[overflow-wrap:anywhere]")).toBe(true);
      expect(options()[0].closest('[data-slot="popover-content"]')?.className).toContain("w-[var(--radix-popover-trigger-width)]");
      expect(options()[0].closest('[data-slot="popover-content"]')?.className).toContain("max-h-[var(--radix-popover-content-available-height)]");
      await act(async () => {
        document.querySelector('[data-slot="command-input"]')?.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
      });
      expect(picker().textContent).toContain(longSessionTitle);
    } finally {
      await dispose();
    }
  });

  it("uses Enter to change workspace and reset pagination without selecting a session", async () => {
    runtimeApiMocks.listFeedbackSessionCandidates.mockImplementation(({ projectId }) => Promise.resolve(
      projectId === older.projectId ? page([older]) : page([recent], "next"),
    ));
    const dispose = await mount();
    try {
      await act(async () => picker().click());
      await vi.waitFor(() => expect(action("common.feedbackNextSessionPage")).toBeTruthy());
      const input = document.querySelector<HTMLInputElement>('[data-slot="command-input"]')!;
      expect(document.activeElement).toBe(input);
      await act(async () => replaceText(input, "task"));
      await vi.waitFor(() => expect(action("common.feedbackNextSessionPage")).toBeTruthy());
      await act(async () => action("common.feedbackNextSessionPage").click());
      await vi.waitFor(() => expect(options()[0]?.textContent).toContain(longSessionTitle));
      expect(runtimeApiMocks.listFeedbackSessionCandidates).toHaveBeenLastCalledWith({ query: "task", projectId: undefined, cursor: "next" });

      await pressEnterOn(workspaceTrigger());
      const workspace = [...workspaceMenu().querySelectorAll<HTMLElement>('[data-slot="select-item"]')]
        .find(option => option.textContent === older.workspaceName)!;
      await pressEnterOn(workspace);

      expect(picker().getAttribute("aria-expanded")).toBe("true");
      expect(runtimeApiMocks.previewFeedbackSessionArchive).not.toHaveBeenCalled();
      await vi.waitFor(() => expect(options()[0]?.textContent).toContain(older.title));
      expect(runtimeApiMocks.listFeedbackSessionCandidates).toHaveBeenLastCalledWith({ query: "task", projectId: older.projectId, cursor: undefined });
      expect(options()).toHaveLength(1);
      expect(input.value).toBe("task");

      await pressEnterOn(workspaceTrigger());
      const allWorkspaces = [...workspaceMenu().querySelectorAll<HTMLElement>('[data-slot="select-item"]')]
        .find(option => option.textContent === "common.feedbackAllWorkspaces")!;
      await pressEnterOn(allWorkspaces);
      await vi.waitFor(() => expect(options()[0]?.textContent).toContain(longSessionTitle));
      expect(runtimeApiMocks.listFeedbackSessionCandidates).toHaveBeenLastCalledWith({ query: "task", projectId: undefined, cursor: undefined });
      expect(runtimeApiMocks.previewFeedbackSessionArchive).not.toHaveBeenCalled();
    } finally {
      await dispose();
    }
  });

  it("stacks the workspace menu above the session panel and bounds it to the trigger", async () => {
    const longName = "WorkspaceWithAnUnbreakableName".repeat(10);
    runtimeApiMocks.listFeedbackSessionCandidates.mockResolvedValue({
      ...page(), workspaces: [{ ...workspaces[0], name: longName }, workspaces[1]],
    });
    const dispose = await mount();
    try {
      await act(async () => picker().click());
      await vi.waitFor(() => expect(workspaceTrigger()).toBeTruthy());
      await pressEnterOn(workspaceTrigger());

      const panelPositioner = document.querySelector('[data-slot="popover-content"]')!
        .closest('[data-radix-popper-content-wrapper]')!;
      const menuPositioner = workspaceMenu().closest('[data-radix-popper-content-wrapper]')!;
      expect(panelPositioner.parentElement?.dataset.slot).toBe("dialog-content");
      expect(menuPositioner.parentElement).toBe(panelPositioner.parentElement);
      expect(panelPositioner.compareDocumentPosition(menuPositioner) & Node.DOCUMENT_POSITION_FOLLOWING)
        .toBe(Node.DOCUMENT_POSITION_FOLLOWING);
      expect(workspaceMenu().classList).toContain("w-[var(--radix-select-trigger-width)]");
      expect(workspaceMenu().classList).toContain("max-w-[var(--radix-select-content-available-width)]");
      const longOption = [...workspaceMenu().querySelectorAll<HTMLElement>('[data-slot="select-item"]')]
        .find(option => option.textContent === longName)!;
      expect(longOption.classList).toContain("[overflow-wrap:anywhere]");
    } finally {
      await dispose();
    }
  });

  it("keeps the current session pinned once when its index result is on a later page", async () => {
    runtimeApiMocks.listFeedbackSessionCandidates.mockImplementation(({ cursor }) => Promise.resolve(
      cursor ? page([older]) : page([recent], "next"),
    ));
    const dispose = await mount(older);
    try {
      await act(async () => picker().click());
      await vi.waitFor(() => expect(action("common.feedbackNextSessionPage")).toBeTruthy());
      await act(async () => action("common.feedbackNextSessionPage").click());
      await vi.waitFor(() => expect(options()).toHaveLength(1));
      expect(options()[0].textContent).toContain("common.feedbackCurrentSession");
      await act(async () => options()[0].click());
      await act(async () => picker().click());
      await act(async () => options().find(option => option.textContent === "common.feedbackNoSession")!.click());
      await act(async () => {
        replaceText(document.querySelector("textarea")!, "Feedback without a session");
        action("common.feedbackSubmit").click();
      });
      expect(runtimeApiMocks.previewFeedbackSessionArchive).toHaveBeenCalledTimes(1);
      expect(runtimeApiMocks.submitFeedback).toHaveBeenCalledWith(expect.objectContaining({
        description: "Feedback without a session", projectId: null, taskId: null, taskUuid: null,
      }));
    } finally {
      await dispose();
    }
  });

  it("lets Enter activate paging and retry without selecting the highlighted session", async () => {
    let resolveRetry!: (value: ReturnType<typeof page>) => void;
    runtimeApiMocks.listFeedbackSessionCandidates
      .mockResolvedValueOnce(page([recent], "next"))
      .mockResolvedValueOnce({ ...page([older]), indexStatus: "partial" })
      .mockImplementationOnce(() => new Promise(resolve => { resolveRetry = resolve; }));
    const pressEnter = async (button: HTMLButtonElement) => {
      await act(async () => {
        button.focus();
        const event = new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true });
        // jsdom does not perform the native button activation after an uncancelled keydown.
        if (button.dispatchEvent(event)) button.click();
      });
      expect(runtimeApiMocks.previewFeedbackSessionArchive).not.toHaveBeenCalled();
      expect(picker().getAttribute("aria-expanded")).toBe("true");
      expect(document.activeElement).toBe(document.querySelector('[data-slot="command-input"]'));
    };
    const dispose = await mount();
    try {
      await act(async () => picker().click());
      await vi.waitFor(() => expect(action("common.feedbackNextSessionPage")).toBeTruthy());
      await pressEnter(action("common.feedbackNextSessionPage"));
      await vi.waitFor(() => expect(action("common.retry")).toBeTruthy());
      await pressEnter(action("common.retry"));
      await vi.waitFor(() => expect(runtimeApiMocks.listFeedbackSessionCandidates).toHaveBeenCalledTimes(3));
      await vi.waitFor(() => expect(action("common.feedbackFirstSessionPage")?.disabled).toBe(true));
      await act(async () => resolveRetry(page([older])));
      await vi.waitFor(() => expect(action("common.feedbackFirstSessionPage")?.disabled).toBe(false));
      await pressEnter(action("common.feedbackFirstSessionPage"));
      await vi.waitFor(() => expect(options()[0]?.textContent).toContain(longSessionTitle));
      expect(runtimeApiMocks.listFeedbackSessionCandidates.mock.calls.map(([query]) => query.cursor))
        .toEqual([undefined, "next", "next", undefined]);
      expect(picker().textContent).toContain("common.feedbackNoSession");
    } finally {
      await dispose();
    }
  });

  it("keeps the current conversation opt-in and ignores obsolete search and archive replies", async () => {
    let staleSearch!: (value: ReturnType<typeof page>) => void;
    let stalePreview!: (value: typeof archive) => void;
    runtimeApiMocks.listFeedbackSessionCandidates.mockImplementation(({ query, cursor }) => {
      if (query === "旧") return new Promise(resolve => { staleSearch = resolve; });
      if (cursor || query) return Promise.resolve(page([older]));
      return Promise.resolve(page([recent, older], "next"));
    });
    runtimeApiMocks.previewFeedbackSessionArchive.mockImplementation((_projectId, taskId) => taskId === older.taskId
      ? new Promise(resolve => { stalePreview = resolve; }) : Promise.resolve(archive));
    const dispose = await mount(older);
    try {
      expect(picker().textContent).toContain("common.feedbackNoSession");
      await act(async () => picker().click());
      await vi.waitFor(() => expect(options()).toHaveLength(2));
      expect(options()[0].textContent).toContain("common.feedbackCurrentSession");
      expect(runtimeApiMocks.previewFeedbackSessionArchive).not.toHaveBeenCalled();
      await act(async () => options()[0].click());
      expect(runtimeApiMocks.previewFeedbackSessionArchive).toHaveBeenCalledWith(older.projectId, older.taskId, older.taskUuid);
      await act(async () => picker().click());
      const input = document.querySelector<HTMLInputElement>('[data-slot="command-input"]')!;
      await act(async () => replaceText(input, "旧"));
      await vi.waitFor(() => expect(staleSearch).toBeTypeOf("function"));
      await act(async () => replaceText(input, "旧会话"));
      await vi.waitFor(() => expect(runtimeApiMocks.listFeedbackSessionCandidates).toHaveBeenCalledWith(expect.objectContaining({ query: "旧会话" })));
      await act(async () => staleSearch(page([recent])));
      expect(options().some(option => option.textContent?.includes(longSessionTitle))).toBe(false);
      await act(async () => replaceText(input, ""));
      await vi.waitFor(() => expect(options().some(option => option.textContent?.includes(longSessionTitle))).toBe(true));
      await act(async () => action("common.feedbackNextSessionPage").click());
      await vi.waitFor(() => expect(runtimeApiMocks.listFeedbackSessionCandidates).toHaveBeenCalledWith(expect.objectContaining({ cursor: "next" })));
      expect(picker().textContent).toContain(older.title);
      await act(async () => action("common.feedbackFirstSessionPage").click());
      await vi.waitFor(() => expect(options().some(option => option.textContent?.includes(longSessionTitle))).toBe(true));
      await act(async () => options().find(option => option.textContent?.includes(longSessionTitle))!.click());
      await act(async () => stalePreview({ ...archive, withinLimits: false }));
      await act(async () => {
        replaceText(document.querySelector("textarea")!, "Feedback details");
        action("common.feedbackSubmit").click();
      });
      expect(runtimeApiMocks.submitFeedback).toHaveBeenCalledWith(expect.objectContaining({
        projectId: recent.projectId, taskId: recent.taskId, taskUuid: recent.taskUuid,
      }));
    } finally {
      await dispose();
    }
  });
});
