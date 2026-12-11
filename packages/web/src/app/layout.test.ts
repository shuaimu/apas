import { describe, expect, it } from "vitest";
import manifest from "../../public/manifest.json";
import RootLayout, { metadata } from "./layout";
import { renderToStaticMarkup } from "react-dom/server";
import { createElement } from "react";
import { TOUCH_LAYOUT_SCRIPT } from "@/lib/touchLayout";

describe("the app added to an iPhone's Home Screen", () => {
  it("opens without Safari's address bar", () => {
    // Next.js writes appleWebApp.capable as the standard tag only; iOS keys
    // full-screen mode on the Apple tag, so it is written out explicitly.
    expect(metadata.appleWebApp).toMatchObject({ capable: true });
    expect(metadata.other).toMatchObject({ "apple-mobile-web-app-capable": "yes" });
    expect(metadata.manifest).toBe("/manifest.json");
    expect(manifest.display).toBe("standalone");
  });
});

describe("the page on a phone or tablet", () => {
  it("marks a touch device before the page's content, so it never paints the desktop layout", () => {
    const html = renderToStaticMarkup(createElement(RootLayout, null, createElement("main", null, "content")));
    const script = html.indexOf(TOUCH_LAYOUT_SCRIPT);
    expect(script).toBeGreaterThan(-1);
    expect(script).toBeLessThan(html.indexOf("<main>"));
  });
});
