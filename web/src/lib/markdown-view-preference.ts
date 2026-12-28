/**
 * Per-extension "rich" / "preview" / "source" preference for documents with the view switch
 * (Markdown: 编辑｜预览｜源码; HTML: 预览｜源码).
 *
 * The choice belongs to the viewer, not to a document: it is remembered across sessions for every
 * file of the same extension, so opening a `.md` file lands directly in the mode the user last
 * used for Markdown. Storage is versioned; malformed or unknown values fall back to the type's
 * default without touching other entries.
 */
export type MarkdownViewMode = 'rich' | 'preview' | 'source';

export const MARKDOWN_VIEW_PREFERENCE_STORAGE_KEY = 'gold-band:markdown-view-mode';
const SCHEMA_VERSION = 1;
export const DEFAULT_MARKDOWN_VIEW_MODE: MarkdownViewMode = 'preview';
/** HTML opens on its source; the sandboxed preview is one switch away. */
export const DEFAULT_HTML_VIEW_MODE: MarkdownViewMode = 'source';

type PreferenceStorage = Pick<Storage, 'getItem' | 'setItem'>;

interface StoredPreference {
  schemaVersion: number;
  byExtension: Record<string, MarkdownViewMode>;
}

function browserStorage(): PreferenceStorage | null {
  if (typeof window === 'undefined') return null;
  try {
    return window.localStorage;
  } catch {
    return null;
  }
}

export function markdownExtensionOf(fileName: string): string {
  const base = fileName.replaceAll('\\', '/').split('/').at(-1) ?? fileName;
  const dot = base.lastIndexOf('.');
  return dot > 0 ? base.slice(dot + 1).toLowerCase() : '';
}

function parse(raw: string | null | undefined): StoredPreference {
  const empty: StoredPreference = { schemaVersion: SCHEMA_VERSION, byExtension: {} };
  if (!raw) return empty;
  try {
    const value: unknown = JSON.parse(raw);
    if (!value || typeof value !== 'object') return empty;
    const stored = value as Partial<StoredPreference>;
    if (stored.schemaVersion !== SCHEMA_VERSION || !stored.byExtension || typeof stored.byExtension !== 'object') return empty;
    const byExtension: Record<string, MarkdownViewMode> = {};
    for (const [extension, mode] of Object.entries(stored.byExtension)) {
      if (extension && (mode === 'rich' || mode === 'preview' || mode === 'source')) byExtension[extension] = mode;
    }
    return { schemaVersion: SCHEMA_VERSION, byExtension };
  } catch {
    return empty;
  }
}

/** `fallback` is the mode for a file type with no stored choice yet (HTML defaults to source). */
export function loadMarkdownViewPreference(
  fileName: string,
  storage: PreferenceStorage | null = browserStorage(),
  fallback: MarkdownViewMode = DEFAULT_MARKDOWN_VIEW_MODE,
): MarkdownViewMode {
  const extension = markdownExtensionOf(fileName);
  if (!extension || !storage) return fallback;
  try {
    return parse(storage.getItem(MARKDOWN_VIEW_PREFERENCE_STORAGE_KEY)).byExtension[extension] ?? fallback;
  } catch {
    return fallback;
  }
}

export function saveMarkdownViewPreference(
  fileName: string,
  mode: MarkdownViewMode,
  storage: PreferenceStorage | null = browserStorage(),
): boolean {
  const extension = markdownExtensionOf(fileName);
  if (!extension || !storage) return false;
  try {
    const stored = parse(storage.getItem(MARKDOWN_VIEW_PREFERENCE_STORAGE_KEY));
    stored.byExtension[extension] = mode;
    storage.setItem(MARKDOWN_VIEW_PREFERENCE_STORAGE_KEY, JSON.stringify(stored));
    return true;
  } catch {
    return false;
  }
}

/** Editor modes for editable Markdown: "preview" is the WYSIWYG live preview. */
export function defaultMarkdownEditorMode(fileName: string): 'live-preview' | 'source' {
  return loadMarkdownViewPreference(fileName) === 'preview' ? 'live-preview' : 'source';
}

export function markdownEditorModeFromView(mode: MarkdownViewMode): 'live-preview' | 'source' {
  return mode === 'preview' ? 'live-preview' : 'source';
}

export function markdownViewFromEditorMode(mode: 'live-preview' | 'source'): MarkdownViewMode {
  return mode === 'live-preview' ? 'preview' : 'source';
}
