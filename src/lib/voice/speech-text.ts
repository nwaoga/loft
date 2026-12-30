/// <reference lib="es2022.intl" />
// What is read aloud from a written answer. Prose only, through the same
// Markdown parser that draws the answer; no model is asked. The written answer
// and its sources are not touched.

import { renderMarkdown } from "../markdown.ts";
import type { ResponseStyle } from "./prefs.svelte";

const MORE = "There is more in the panel.";
const IN_PANEL = "The answer is mostly code or a table. It is in the panel.";

const ENTITIES: Record<string, string> = { lt: "<", gt: ">", quot: '"', amp: "&" };
const unescape = (html: string) => html.replace(/&(lt|gt|quot|amp);/g, (_, name: string) => ENTITIES[name]);

/** Words only, without citation markers or addresses. */
function tidy(text: string): string {
  return text
    .replace(/\b(?:https?|file):\/\/[^\s)\]]*[^\s)\].,;:!?]/gi, "")
    .replace(/\bwww\.[^\s)\]]*[^\s)\].,;:!?]/gi, "")
    // [1], [2, 3], [faq.txt], (faq.txt), (source: faq.txt, page 2)
    .replace(/\[(?:\d+(?:\s*[,–-]\s*\d+)*|(?:sources?:\s*)?[^\][]*\.[a-z0-9]{1,5}(?:,[^\][]*)?)\]/gi, "")
    .replace(/\((?:sources?:\s*)?[\w .-]+\.(?:txt|md|pdf|docx|xlsx|pptx|csv)(?:,[^()]*)?\)/gi, "")
    .replace(/\(\s*\)/g, "")
    .replace(/\s+([.,;:!?])/g, "$1")
    .replace(/\s+/g, " ")
    .trim();
}

/** The first complete sentence that says something, with any short lead-in. */
function firstUseful(prose: string): { text: string; more: boolean } {
  const sentences = [...new Intl.Segmenter("en", { granularity: "sentence" }).segment(prose)].map((s) => s.segment);
  let text = "";
  let used = 0;
  while (used < sentences.length) {
    text += sentences[used++];
    // "Yes." and "Here is what I found:" promise something; read on.
    if (text.trim().split(/\s+/).length >= 4 && !text.trim().endsWith(":")) break;
  }
  return { text: text.trim(), more: used < sentences.length };
}

export function speechText(answer: string, style: ResponseStyle = "standard"): string {
  const html = renderMarkdown(answer);
  let skipped = 0;
  const kept = html.replace(/<pre>[\s\S]*?<\/pre>|<div class="md-table">[\s\S]*?<\/div>/g, (block) => {
    skipped += block.replace(/<[^>]*>/g, " ").trim().length;
    return " ";
  });
  // Each paragraph, heading and list item ends like a sentence.
  const lines = kept
    .split(/<\/(?:p|li|h[1-6]|blockquote)>|<br>|<(?:ul|ol)[^>]*>/)
    .map((line) => tidy(unescape(line.replace(/<[^>]*>/g, ""))))
    .filter((line) => /[\p{L}\p{N}]/u.test(line))
    .map((line) => (/[.!?:;,]$/.test(line) ? line : `${line}.`));
  const prose = lines.join(" ");
  if (skipped > prose.length) return IN_PANEL;
  if (style !== "brief" || !prose) return prose;
  const first = firstUseful(prose);
  return first.more || skipped ? `${first.text} ${MORE}` : first.text;
}
