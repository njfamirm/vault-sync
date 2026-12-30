import { describe, expect, test } from "bun:test";

import * as core from "../src/wasm";

describe("WASM links, markdown links, rewriter, and frontmatter", () => {
  test("parses and resolves wikilinks by explicit rules", () => {
    const text =
      "Intro [[Alpha]] and [[dir/beta|Beta]] and [[gamma#Heading|G]].\n```\n[[inside-fence]]\n```\n[[delta]]\n";
    expect(core.extractWikilinkTargets(text)).toEqual([
      "Alpha",
      "dir/beta",
      "gamma",
      "delta",
    ]);
    const live = ["Alpha.md", "dir/beta.md", "x/dup.md", "y/dup.md", "image.png"];
    expect(core.resolveLinkTarget("Alpha", live)).toBe("Alpha.md");
    expect(core.resolveLinkTarget("dir/beta", live)).toBe("dir/beta.md");
    expect(core.resolveLinkTarget("dir/beta.md", live)).toBe("dir/beta.md");
    expect(core.resolveLinkTarget("beta", live)).toBe("dir/beta.md");
    expect(core.resolveLinkTarget("image.png", live)).toBe("image.png");
    expect(core.resolveLinkTarget("dup", live)).toBeUndefined();
    expect(core.resolveLinkTarget("missing", live)).toBeUndefined();
  });

  test("parses and resolves markdown links explicitly", () => {
    const text =
      "See [Alpha](notes/alpha.md) and ![pic](img/pic.png \"title\").\nAngle [Beta](<my note.md>).\n```\n[code](inside.md)\n```\n[ext](https://example.com/a)\n";
    const links = core.extractMarkdownLinks(text);
    expect(links.map((link) => link.target)).toEqual([
      "notes/alpha.md",
      "img/pic.png",
      "my note.md",
      "https://example.com/a",
    ]);
    expect(links[0].label).toBe("Alpha");
    expect(links[1].is_image).toBe(true);
    expect(links[0].is_image).toBe(false);

    const live = ["notes/a.md", "notes/b.md", "shared.md", "other/shared.md"];
    expect(core.resolveMarkdownLink("notes/a.md", "index.md", live)).toBe(
      "notes/a.md",
    );
    expect(core.resolveMarkdownLink("a.md", "notes/b.md", live)).toBe(
      "notes/a.md",
    );
    expect(core.resolveMarkdownLink("./a.md#H", "notes/b.md", live)).toBe(
      "notes/a.md",
    );
    expect(core.resolveMarkdownLink("../shared.md", "notes/b.md", live)).toBe(
      "shared.md",
    );
    expect(core.resolveMarkdownLink("/notes/b.md", "index.md", live)).toBe(
      "notes/b.md",
    );
    // Root and relative candidates both exist and differ -> ambiguous -> unresolved.
    expect(
      core.resolveMarkdownLink("shared.md", "other/a.md", live),
    ).toBeUndefined();
    expect(
      core.resolveMarkdownLink("https://example.com", "index.md", live),
    ).toBeUndefined();
    expect(core.resolveMarkdownLink("#heading", "index.md", live)).toBeUndefined();
    expect(
      core.resolveMarkdownLink("../../escape.md", "notes/a.md", live),
    ).toBeUndefined();
  });

  test("rewrites wikilinks and markdown links on rename, preserving style and code fences", () => {
    const liveBefore = [
      "Alpha.md",
      "notes/other.md",
      "index.md",
      "archive/Alpha.md",
      "old name.md",
      "new name.md",
    ];
    const text = [
      "Wikilinks: [[Alpha]], [[Alpha#Heading|Alias]], [[Alpha.md]], [[missing]].",
      'Markdown: [root](Alpha.md "title"), [rel](./Alpha.md#Part), [angle](<Alpha.md>).',
      "Other note: [[notes/other]] [other](notes/other.md)",
      "```",
      "[[Alpha]] and [code](Alpha.md)",
      "```",
    ].join("\n");
    const rewritten = core.rewriteLinks(
      text,
      "index.md",
      "Alpha.md",
      "archive/Alpha.md",
      liveBefore,
    );
    expect(rewritten).toContain(
      "Wikilinks: [[archive/Alpha]], [[archive/Alpha#Heading|Alias]], [[archive/Alpha]], [[missing]].",
    );
    expect(rewritten).toContain(
      'Markdown: [root](archive/Alpha.md "title"), [rel](./archive/Alpha.md#Part), [angle](<archive/Alpha.md>).',
    );
    expect(rewritten).toContain("Other note: [[notes/other]] [other](notes/other.md)");
    expect(rewritten).toContain("```\n[[Alpha]] and [code](Alpha.md)\n```");
    const spaced = core.rewriteLinks(
      "[space](old%20name.md) and [[old name]]\r\n",
      "index.md",
      "old name.md",
      "new name.md",
      liveBefore,
    );
    expect(spaced).toBe("[space](new%20name.md) and [[new name]]\r\n");

    const fromSubfolder = core.rewriteLinks(
      "[up](../Alpha.md) and [[other]]",
      "notes/other.md",
      "Alpha.md",
      "archive/Alpha.md",
      ["Alpha.md", "notes/other.md", "archive/Alpha.md"],
    );
    expect(fromSubfolder).toBe("[up](../archive/Alpha.md) and [[other]]");

    // Ambiguous wikilinks and external links are untouched.
    const ambiguous = "[[dup]] [x](https://example.com)";
    expect(
      core.rewriteLinks(ambiguous, "index.md", "a/dup.md", "c/dup.md", [
        "a/dup.md",
        "b/dup.md",
      ]),
    ).toBe(ambiguous);
  });

  test("parses and updates frontmatter with the explicit core subset", () => {
    const text = "---\ntitle: \"My Note\"\ntags: [alpha, \"#beta\", alpha]\nstatus: draft\n---\nBody\n";
    const info = core.parseFrontmatter(text);
    expect(info.present).toBe(true);
    expect(info.title).toBe("My Note");
    expect(info.tags).toEqual(["alpha", "beta"]);
    expect(info.fields.status).toBe("draft");

    const block = core.parseFrontmatter("---\ntags:\n  - one\n  - two\n---\n");
    expect(block.tags).toEqual(["one", "two"]);
    expect(core.parseFrontmatter("no frontmatter").present).toBe(false);

    expect(core.setFrontmatterField("hello\n", "title", "Hello")).toBe(
      "---\ntitle: Hello\n---\nhello\n",
    );
    expect(
      core.setFrontmatterField(text, "title", "Updated"),
    ).toContain("title: Updated");
    expect(core.setFrontmatterField("x", "bad key", "v")).toBeUndefined();
    expect(core.setFrontmatterField("x", "key", "a\nb")).toBeUndefined();
  });
});
