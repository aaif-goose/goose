/**
 * The HTML that mammoth makes from a .docx is content of a file, so it is not trusted.
 * This keeps a short list of plain elements and drops every other element, every attribute
 * that can run script or load a resource, and every link target. The text always stays.
 */

const KEPT_ELEMENTS = new Set([
  'p',
  'br',
  'h1',
  'h2',
  'h3',
  'h4',
  'h5',
  'h6',
  'strong',
  'b',
  'em',
  'i',
  'u',
  's',
  'sup',
  'sub',
  'span',
  'a',
  'ul',
  'ol',
  'li',
  'blockquote',
  'pre',
  'code',
  'table',
  'thead',
  'tbody',
  'tr',
  'th',
  'td',
  'img',
]);
// Removed with all that is inside them.
const DROPPED_WITH_CONTENT = new Set([
  'script',
  'style',
  'iframe',
  'object',
  'embed',
  'link',
  'meta',
  'base',
  'form',
  'template',
  'svg',
  'math',
  'noscript',
  'head',
  'title',
]);
const KEPT_ATTRIBUTES: Record<string, readonly string[]> = {
  td: ['colspan', 'rowspan'],
  th: ['colspan', 'rowspan'],
  ol: ['start'],
  img: ['alt'],
};
const INLINE_IMAGE = /^data:image\/(png|jpe?g|gif|webp|bmp);base64,[a-z0-9+/=\s]+$/i;

function cleanChildren(source: Node, target: Node, doc: globalThis.Document) {
  for (const child of Array.from(source.childNodes)) {
    if (child.nodeType === Node.TEXT_NODE) {
      target.appendChild(doc.createTextNode(child.textContent ?? ''));
      continue;
    }
    if (!(child instanceof Element)) continue;

    const name = child.tagName.toLowerCase();
    if (DROPPED_WITH_CONTENT.has(name)) continue;
    if (!KEPT_ELEMENTS.has(name)) {
      cleanChildren(child, target, doc);
      continue;
    }

    if (name === 'img') {
      const src = child.getAttribute('src') ?? '';
      if (!INLINE_IMAGE.test(src)) continue;
      const image = doc.createElement('img');
      image.setAttribute('src', src);
      image.setAttribute('alt', child.getAttribute('alt') ?? '');
      target.appendChild(image);
      continue;
    }

    // A link keeps its text and loses its target: this is a reading surface, and a click on a
    // link in a document must not move the app to a different page.
    const clean = doc.createElement(name === 'a' ? 'span' : name);
    for (const attribute of KEPT_ATTRIBUTES[name] ?? []) {
      const value = child.getAttribute(attribute);
      if (value !== null && /^\d{1,4}$/.test(value)) clean.setAttribute(attribute, value);
    }
    cleanChildren(child, clean, doc);
    target.appendChild(clean);
  }
}

export function sanitizeDocxHtml(html: string): string {
  const parsed = new DOMParser().parseFromString(html, 'text/html');
  const clean = parsed.implementation.createHTMLDocument('');
  cleanChildren(parsed.body, clean.body, clean);
  return clean.body.innerHTML;
}
