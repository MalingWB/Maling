import { createContext, useContext, useState, type ReactNode } from 'react';
import { NodeViewWrapper, ReactNodeViewRenderer, type ReactNodeViewProps } from '@tiptap/react';
import { useTranslation } from 'react-i18next';
import { ImageIcon } from 'lucide-react';

const Resolution = createContext<((raw: string) => string | null) | null>(null);

export function RichImageResolutionProvider({ resolve, children }: { resolve: (raw: string) => string | null; children: ReactNode }) {
  return <Resolution.Provider value={resolve}>{children}</Resolution.Provider>;
}

// Keep the source in the Markdown node, never in a loadable attribute without a grant/trust decision.
function RichImageNodeView({ node }: ReactNodeViewProps) {
  const { t } = useTranslation();
  const raw = String(node.attrs.src ?? '');
  const alt = String(node.attrs.alt ?? '');
  const resolved = useContext(Resolution)?.(raw) ?? null;
  const [failed, setFailed] = useState<string | null>(null);
  const load = resolved !== null && failed !== resolved;
  return (
    <NodeViewWrapper as="span" data-gb-rich-image={load ? 'loaded' : 'placeholder'} data-raw-src={raw}>
      {load ? <img src={resolved} alt={alt} decoding="async" referrerPolicy="no-referrer" draggable={false} onError={() => setFailed(resolved)} /> : (
        <span className="inline-flex items-center gap-1 text-muted-foreground"><ImageIcon className="size-3.5" aria-hidden="true" />{alt || raw}{resolved && failed === resolved ? ` — ${t('common.imageNotAvailable')}` : ''}</span>
      )}
    </NodeViewWrapper>
  );
}

export const richImageNodeView = () => ReactNodeViewRenderer(RichImageNodeView);
