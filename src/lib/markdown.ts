// Markdown, as chat models write it, to HTML for an answer.
//
// Small on purpose: headings, paragraphs, lists (nested, numbered), fenced
// code, quotes, tables, rules, and bold / italic / struck / code inside a
// line. Every piece of the answer is escaped before any tag is added, and no
// tag carries anything from the answer but text: what a model (or a file it
// quotes) writes can never become markup or script. Links are shown as their
// text, with the address as a tooltip: a click must not take the app's own
// window to a web page.
//
// An answer is rendered again as each piece arrives, so half-written Markdown
// has to read well: an open code fence is a code block to the end, and an
// unclosed `**` stays as typed until its other half comes.

const escapeHtml = (text: string): string =>
  text.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");

/** Bold, italic, struck-through text and links, in text that is already escaped. */
function emphasis(escaped: string): string {
  // [text](address): the text, with the address on hover. The addresses are
  // set aside first, so that an underscore in one is not read as emphasis.
  const addresses: string[] = [];
  return escaped
    .replace(/\u0000/g, "")
    .replace(/\[([^\]\n]+)\]\(([^)\s]+)\)/g, (_, text: string, url: string) => {
      if (text === url) return `\u0000${addresses.push(url) - 1}\u0000`;
      return `<span class="md-link" title="\u0000${addresses.push(url) - 1}\u0000">${text}</span>`;
    })
    .replace(/\*\*(?=\S)([^\n]*?\S)\*\*/g, "<strong>$1</strong>")
    .replace(/(^|[^\w])__(?=\S)([^\n]*?\S)__(?!\w)/g, "$1<strong>$2</strong>")
    .replace(/(^|[^*\w])\*(?=[^\s*])([^*\n]*?[^\s*])\*(?!\*)/g, "$1<em>$2</em>")
    .replace(/(^|[^\w])_(?=[^\s_])([^_\n]*?[^\s_])_(?!\w)/g, "$1<em>$2</em>")
    .replace(/~~(?=\S)([^\n]*?\S)~~/g, "<del>$1</del>")
    .replace(/\u0000(\d+)\u0000/g, (_, n: string) => addresses[Number(n)] ?? "");
}

/** One line of text: code spans kept as written, the rest with its emphasis. */
function inline(text: string): string {
  let out = "";
  let rest = text;
  for (;;) {
    const open = rest.match(/`+/);
    if (!open || open.index === undefined) break;
    const ticks = open[0];
    const from = open.index + ticks.length;
    const close = rest.indexOf(ticks, from);
    if (close < 0) break; // not closed (yet): plain text
    out += emphasis(escapeHtml(rest.slice(0, open.index)));
    out += `<code>${escapeHtml(rest.slice(from, close).trim())}</code>`;
    rest = rest.slice(close + ticks.length);
  }
  return out + emphasis(escapeHtml(rest));
}

const FENCE = /^\s{0,3}(```+|~~~+)\s*([\w+#.-]*)\s*$/;
const HEADING = /^\s{0,3}(#{1,6})\s+(.*?)\s*#*\s*$/;
const RULE = /^\s{0,3}([-*_])(\s*\1){2,}\s*$/;
const QUOTE = /^\s{0,3}>\s?(.*)$/;
const ITEM = /^(\s*)([-*+]|\d{1,9}[.)])\s+(.*)$/;
const TABLE_RULE = /^\s*\|?\s*:?-+:?\s*(\|\s*:?-+:?\s*)*\|?\s*$/;

const indentOf = (line: string): number => line.match(/^\s*/)![0].replace(/\t/g, "    ").length;

/** The cells of one table row. */
function cells(row: string): string[] {
  const trimmed = row.trim().replace(/^\|/, "").replace(/\|$/, "");
  return trimmed.split(/(?<!\\)\|/).map((c) => c.trim().replace(/\\\|/g, "|"));
}

/** A list: the items at the indent of the first line, deeper lines inside them. */
function list(lines: string[]): string {
  const first = lines[0].match(ITEM)!;
  const base = indentOf(lines[0]);
  const ordered = /\d/.test(first[2]);
  const start = ordered ? parseInt(first[2], 10) : 1;
  const items: { text: string[]; inner: string[] }[] = [];
  for (const line of lines) {
    const item = line.match(ITEM);
    const last = items[items.length - 1];
    if (item && (indentOf(line) <= base + 1 || !last)) {
      items.push({ text: [item[3]], inner: [] });
    } else if (item || last.inner.length) {
      last.inner.push(line); // a list inside this item
    } else if (line.trim()) {
      last.text.push(line.trim()); // the item's text goes on
    }
  }
  const body = items
    .map((it) => `<li>${it.text.map(inline).join("<br>")}${it.inner.length ? list(it.inner) : ""}</li>`)
    .join("");
  return ordered ? `<ol${start !== 1 ? ` start="${start}"` : ""}>${body}</ol>` : `<ul>${body}</ul>`;
}

function blocks(lines: string[]): string[] {
  const out: string[] = [];
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    if (!line.trim()) {
      i++;
      continue;
    }

    const fence = line.match(FENCE);
    if (fence) {
      const code: string[] = [];
      i++;
      // To the closing fence, or to the end while the answer is being written.
      while (i < lines.length && !(lines[i].trim().startsWith(fence[1]) && /^[`~]+$/.test(lines[i].trim()))) {
        code.push(lines[i++]);
      }
      i++;
      const lang = fence[2] ? `<span class="md-lang">${escapeHtml(fence[2])}</span>` : "";
      out.push(`<pre>${lang}<code>${escapeHtml(code.join("\n"))}</code></pre>`);
      continue;
    }

    const heading = line.match(HEADING);
    if (heading) {
      out.push(`<h${heading[1].length}>${inline(heading[2])}</h${heading[1].length}>`);
      i++;
      continue;
    }

    if (RULE.test(line)) {
      out.push("<hr>");
      i++;
      continue;
    }

    if (QUOTE.test(line)) {
      const quoted: string[] = [];
      while (i < lines.length && QUOTE.test(lines[i])) quoted.push(lines[i++].match(QUOTE)![1]);
      out.push(`<blockquote>${blocks(quoted).join("")}</blockquote>`);
      continue;
    }

    if (line.includes("|") && i + 1 < lines.length && lines[i + 1].includes("-") && TABLE_RULE.test(lines[i + 1])) {
      const head = cells(line);
      const align = cells(lines[i + 1]).map((c) => (/^:-+:$/.test(c) ? "center" : /-:$/.test(c) ? "right" : ""));
      const at = (n: number) => (align[n] ? ` style="text-align:${align[n]}"` : "");
      i += 2;
      const rows: string[] = [];
      while (i < lines.length && lines[i].trim() && lines[i].includes("|")) {
        const row = cells(lines[i++]);
        rows.push(`<tr>${head.map((_, n) => `<td${at(n)}>${inline(row[n] ?? "")}</td>`).join("")}</tr>`);
      }
      out.push(
        `<div class="md-table"><table><thead><tr>${head.map((c, n) => `<th${at(n)}>${inline(c)}</th>`).join("")}</tr></thead>` +
          `<tbody>${rows.join("")}</tbody></table></div>`,
      );
      continue;
    }

    if (ITEM.test(line)) {
      const listed: string[] = [];
      // Items, their indented lines, and single blank lines between items.
      while (i < lines.length) {
        const here = lines[i];
        if (ITEM.test(here) || (here.trim() && indentOf(here) >= 2 && listed.length)) {
          listed.push(here);
        } else if (!here.trim() && i + 1 < lines.length && (ITEM.test(lines[i + 1]) || indentOf(lines[i + 1]) >= 2) && lines[i + 1].trim()) {
          // a "loose" list: the blank line is not the end of it
        } else {
          break;
        }
        i++;
      }
      out.push(list(listed));
      continue;
    }

    const para: string[] = [];
    while (
      i < lines.length &&
      lines[i].trim() &&
      !FENCE.test(lines[i]) &&
      !HEADING.test(lines[i]) &&
      !RULE.test(lines[i]) &&
      !QUOTE.test(lines[i]) &&
      !(ITEM.test(lines[i]) && para.length)
    ) {
      para.push(lines[i++].trim());
    }
    // A line break in the answer is kept: models use them for short lists.
    out.push(`<p>${para.map(inline).join("<br>")}</p>`);
  }
  return out;
}

/**
 * An answer's Markdown as HTML that is safe to put on the page. With `caret`,
 * the writing cursor is placed at the end of the last piece of text.
 */
export function renderMarkdown(source: string, caret = false): string {
  const html = blocks(source.replace(/\r\n?/g, "\n").split("\n")).join("");
  if (!caret) return html;
  const cursor = '<span class="caret"></span>';
  // Inside the last block, so that it follows the text and not a new line.
  const tail = html.match(/(?:<\/(?:p|li|ul|ol|h[1-6]|blockquote|code|pre|td|tr|tbody|table|div)>)+$/);
  return tail ? html.slice(0, tail.index) + cursor + tail[0] : html + cursor;
}
