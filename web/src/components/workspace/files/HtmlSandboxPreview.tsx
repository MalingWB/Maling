/**
 * Content Security Policy applied to the framed document (iframe `csp` attribute): the page may
 * style itself and show embedded images, but loads nothing from the network.
 */
export const HTML_PREVIEW_CSP = "default-src 'none'; img-src data: blob:; style-src 'unsafe-inline'; font-src data:";

/**
 * In-place render of an HTML document for the「预览」side of the switch, the HTML counterpart of the
 * Markdown rendered view. The frame is fully sandboxed (no scripts, no forms, no same-origin
 * access, no top navigation) and cut off from the network, so an agent-written page cannot run
 * anything; pages that rely on scripts or external assets degrade here — the Globe button renders
 * them fully in the built-in browser.
 */
export function HtmlSandboxPreview({ value, title }: { value: string; title: string }) {
  return (
    <iframe
      aria-label={title}
      sandbox=""
      referrerPolicy="no-referrer"
      srcDoc={value}
      {...{ csp: HTML_PREVIEW_CSP }}
      className="h-full w-full border-0 bg-white"
      data-html-preview="true"
    />
  );
}
