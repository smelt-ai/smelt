import { describe, expect, test } from "bun:test";
import { fileLinkIntent, isMarkdownFile, prefersQuickLook, previewLanguageForPath } from "../model.js";

describe("fileLinkIntent", () => {
  const link = (path, modifiers = {}, machine = null) => ({ machine, path, line: null, modifiers });

  test("plain click previews, cmd-click reveals on macOS", () => {
    expect(fileLinkIntent(link("/a/main.rs"), "darwin")).toBe("preview");
    expect(fileLinkIntent(link("/a/main.rs", { platform: true }), "darwin")).toBe("reveal");
    expect(fileLinkIntent(link("/a/main.rs", { control: true }), "darwin")).toBe("preview");
  });

  test("ctrl-click reveals elsewhere", () => {
    expect(fileLinkIntent(link("C:\\a\\main.rs", { control: true }), "windows")).toBe("reveal");
    expect(fileLinkIntent(link("C:\\a\\main.rs", { platform: true }), "windows")).toBe("preview");
  });

  test("local media goes straight to Quick Look on macOS only", () => {
    expect(fileLinkIntent(link("/a/demo.MP4"), "darwin")).toBe("quick_look");
    expect(fileLinkIntent(link("/a/demo.mp4", {}, "remote-1"), "darwin")).toBe("preview");
    expect(fileLinkIntent(link("C:\\a\\demo.mp4"), "windows")).toBe("preview");
    expect(fileLinkIntent(link("/a/demo.mp4", { platform: true }), "darwin")).toBe("reveal");
  });
});

test("prefersQuickLook looks at the extension only", () => {
  expect(prefersQuickLook("/a/b/report.pdf")).toBe(true);
  expect(prefersQuickLook("/a/b.mov/readme")).toBe(false);
  expect(prefersQuickLook("/a/.mp4")).toBe(false);
  expect(prefersQuickLook("/a/notes.md")).toBe(false);
});

test("preview language follows the files view", () => {
  expect(previewLanguageForPath("/a/main.RS")).toBe("rs");
  expect(previewLanguageForPath("/a/Makefile")).toBe("makefile");
  expect(isMarkdownFile("/a/README.md")).toBe(true);
  expect(isMarkdownFile("/a/notes.txt")).toBe(false);
});
