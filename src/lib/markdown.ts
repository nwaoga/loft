/**
 * Light markdown → safe HTML for Loft answers.
 * Escapes HTML first, then applies a small subset: fences, inline code,
 * bold/italic, lists, and paragraphs. No raw HTML is allowed through.
 */

function escapeHtml(text: string): string {
  return text
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

function inline(text: string): string {
  // Inline code first so emphasis markers inside it stay literal.
  let out = text.replace(/`([^`]+)`/g, "<code>$1</code>");
  out = out.replace(/\*\*([^*]+)\*\*/g, "<strong>$1</strong>");
  // Single *emphasis* — skip leftover markers from bold.
  out = out.replace(/\*([^*]+)\*/g, "<em>$1</em>");
  return out;
}

/** Convert a finished or in-progress answer to HTML. */
export function renderAnswerMarkdown(source: string): string {
  if (!source) return "";
  const escaped = escapeHtml(source);
  const parts: string[] = [];
  // Split on fenced code blocks; odd indices after split on the fence pattern
  // are the fence bodies when we walk with a simple scanner.
  const fence = /```([^\n`]*)\n?([\s\S]*?)```/g;
  let last = 0;
  let match: RegExpExecArray | null;
  while ((match = fence.exec(escaped))) {
    if (match.index > last) {
      parts.push(renderBlocks(escaped.slice(last, match.index)));
    }
    const lang = match[1].trim();
    const code = match[2].replace(/\n$/, "");
    parts.push(
      `<pre class="md-code"${lang ? ` data-lang="${lang}"` : ""}><code>${code}</code></pre>`,
    );
    last = match.index + match[0].length;
  }
  if (last < escaped.length) {
    parts.push(renderBlocks(escaped.slice(last)));
  }
  return parts.join("");
}

function renderBlocks(text: string): string {
  const lines = text.split(/\r?\n/);
  const html: string[] = [];
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    if (!line.trim()) {
      i += 1;
      continue;
    }
    // Unordered list
    if (/^\s*[-*]\s+/.test(line)) {
      const items: string[] = [];
      while (i < lines.length && /^\s*[-*]\s+/.test(lines[i])) {
        items.push(`<li>${inline(lines[i].replace(/^\s*[-*]\s+/, ""))}</li>`);
        i += 1;
      }
      html.push(`<ul>${items.join("")}</ul>`);
      continue;
    }
    // Ordered list
    if (/^\s*\d+\.\s+/.test(line)) {
      const items: string[] = [];
      while (i < lines.length && /^\s*\d+\.\s+/.test(lines[i])) {
        items.push(`<li>${inline(lines[i].replace(/^\s*\d+\.\s+/, ""))}</li>`);
        i += 1;
      }
      html.push(`<ol>${items.join("")}</ol>`);
      continue;
    }
    // Paragraph: gather consecutive non-empty, non-list lines.
    const para: string[] = [];
    while (
      i < lines.length &&
      lines[i].trim() &&
      !/^\s*[-*]\s+/.test(lines[i]) &&
      !/^\s*\d+\.\s+/.test(lines[i])
    ) {
      para.push(lines[i]);
      i += 1;
    }
    html.push(`<p>${inline(para.join(" "))}</p>`);
  }
  return html.join("");
}
