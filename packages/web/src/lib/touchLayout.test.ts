import { afterEach, describe, expect, it } from "vitest";
import { TOUCH_LAYOUT_CLASS, TOUCH_LAYOUT_DETECT, TOUCH_LAYOUT_SCRIPT } from "./touchLayout";

// Evaluates the inline script's own device test, as the page runs it.
function detect(userAgent: string, maxTouchPoints: number, coarsePointer: boolean): boolean {
  const run = new Function(`return (${TOUCH_LAYOUT_DETECT});`)() as (
    n: { userAgent: string; maxTouchPoints: number },
    w: { matchMedia: (q: string) => { matches: boolean } },
  ) => boolean;
  return run(
    { userAgent, maxTouchPoints },
    { matchMedia: (q) => ({ matches: q === "(pointer: coarse)" && coarsePointer }) },
  );
}

const IPHONE = "Mozilla/5.0 (iPhone; CPU iPhone OS 27_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/27.1 Mobile/15E148 Safari/604.1";
const IPAD_DESKTOP_SITE = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/27.1 Safari/605.1.15";
const MAC = IPAD_DESKTOP_SITE;
const ANDROID_TABLET = "Mozilla/5.0 (Linux; Android 16; SM-X910) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/142.0.0.0 Safari/537.36";
const LINUX_DESKTOP = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/142.0.0.0 Safari/537.36";
const WINDOWS = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/142.0.0.0 Safari/537.36";

describe("which devices get the phone layout at any width", () => {
  afterEach(() => {
    document.documentElement.classList.remove(TOUCH_LAYOUT_CLASS);
  });

  it("takes phones and tablets, including an iPad or iPhone Duo asking for desktop sites", () => {
    expect(detect(IPHONE, 5, true)).toBe(true);
    expect(detect(IPAD_DESKTOP_SITE, 5, false)).toBe(true);
    expect(detect(ANDROID_TABLET, 10, true)).toBe(true);
    // Android Chrome in desktop mode sends a desktop user agent.
    expect(detect(LINUX_DESKTOP, 10, true)).toBe(true);
  });

  it("leaves desktops and touch-screen laptops on the desktop layout", () => {
    expect(detect(MAC, 0, false)).toBe(false);
    expect(detect(LINUX_DESKTOP, 0, false)).toBe(false);
    expect(detect(WINDOWS, 10, false)).toBe(false);
  });

  it("marks the page from the inline script, and never throws", () => {
    // jsdom's user agent is a desktop one and it has no matchMedia.
    new Function(TOUCH_LAYOUT_SCRIPT)();
    expect(document.documentElement.classList.contains(TOUCH_LAYOUT_CLASS)).toBe(false);

    const original = Object.getOwnPropertyDescriptor(window.navigator, "userAgent");
    Object.defineProperty(window.navigator, "userAgent", { configurable: true, value: IPHONE });
    try {
      new Function(TOUCH_LAYOUT_SCRIPT)();
      expect(document.documentElement.classList.contains(TOUCH_LAYOUT_CLASS)).toBe(true);
    } finally {
      if (original) Object.defineProperty(window.navigator, "userAgent", original);
      else delete (window.navigator as unknown as Record<string, unknown>).userAgent;
    }
  });
});
