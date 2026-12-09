import assert from "node:assert/strict";
import { describe, test } from "node:test";
import { draftTitle } from "../src/title_field.ts";

describe("draftTitle: the title a session edit sends", () => {
  test("an untouched field sends the stored title, not the input's copy", () => {
    // A title stored before the title rule, with a line break the one-line
    // input dropped on load: unchanged, so the service does not judge it.
    const original = "first line\nsecond";
    assert.equal(draftTitle("first linesecond", "first linesecond", original), original);
  });

  test("an edited field sends what was typed", () => {
    assert.equal(draftTitle("renamed", "first linesecond", "first line\nsecond"), "renamed");
  });
});
