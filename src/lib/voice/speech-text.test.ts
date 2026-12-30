import assert from "node:assert/strict";
import { test } from "node:test";
import { speechText } from "./speech-text.ts";

test("prose is read without its Markdown", () => {
  assert.equal(
    speechText("**Yes.** Sales are queued *locally* & points are added when the connection returns."),
    "Yes. Sales are queued locally & points are added when the connection returns.",
  );
});

test("code, tables, addresses and citation markers are left out", () => {
  const answer = [
    "The support line is open 7am to 9pm every day [1] (faq.txt).",
    "",
    "See https://example.com/help or [the guide](https://example.com/guide) [2, 3].",
    "",
    "```sh",
    "secret --flag",
    "```",
    "",
    "| a | b |",
    "|---|---|",
    "| 1 | 2 |",
  ].join("\n");
  assert.equal(speechText(answer), "The support line is open 7am to 9pm every day. See or the guide.");
});

test("numbers and qualifications are kept", () => {
  const answer = "It costs £7.50 (excluding VAT), unless paid by 5 May. Refunds take 3-5 days.";
  assert.equal(speechText(answer), answer);
});

test("list items are read as sentences", () => {
  assert.equal(speechText("Two steps:\n\n- Join at the till\n- Give a phone number"), "Two steps: Join at the till. Give a phone number.");
});

test("brief reads the first useful sentence and says there is more", () => {
  assert.equal(
    speechText("Yes. Sales are queued locally. Points are added later.", "brief"),
    "Yes. Sales are queued locally. There is more in the panel.",
  );
  assert.equal(speechText("Sales are queued on the till.", "brief"), "Sales are queued on the till.");
});

test("an answer that is mostly code or a table points at the panel", () => {
  const answer = "Run:\n\n```\nnpm install\nnpm run fetch-llama\n```";
  assert.equal(speechText(answer), "The answer is mostly code or a table. It is in the panel.");
});

test("nothing to say is empty", () => {
  assert.equal(speechText(""), "");
  assert.equal(speechText("[1]", "brief"), "");
});
